//! `climbid-engine desk`: a local web server for drawing route lines on reference photos.
//!
//! All reading, checking and writing of sidecars happens here. The page in
//! `web/` only handles pointer input and draws the overlay.

use crate::auth::Crags;
use anyhow::{Context, Result};
use axum::Extension;
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use climbid_engine_topo::folder::{self, Folder, PhotoEntry};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::{Climb, Pack, sort_left_to_right};
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::store::{
    Alias, CLIENT_LINE_METHODS, Check, Note, Origin, Store, Trashed, VoiceInfo, line_hash,
};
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

/// The longest display name, in characters.
pub const MAX_NAME_CHARS: usize = 80;

/// Who made a change, when the desk is behind sign-in. The server's guard sets it.
#[derive(Clone, Debug)]
pub struct Actor(pub climbid_engine_topo::db::Person);

/// Which photos the signed-in editor may see and change, by their area. The
/// server's guard sets it; without it (the local desk) every photo is open.
#[derive(Clone, Debug)]
pub struct Scope(pub Crags);

pub(crate) fn crags(scope: Option<Extension<Scope>>) -> Crags {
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
    /// Set on the desk, by photo id, as saved in the store.
    set: BTreeMap<String, String>,
}

pub struct State {
    /// The photos. Web capture adds to it while serving.
    folder: RwLock<Folder>,
    /// Sidecars, their history, names, desk-set areas and deleted photos.
    store: Arc<Store>,
    pack: Option<Pack>,
    /// Photo facts by id. Reading one hashes a 5 MB file, so keep them.
    facts: Mutex<HashMap<String, PhotoFacts>>,
    /// Keep the previous version of a sidecar in the store's history on save.
    keep_history: bool,
    on_save: Option<SaveHook>,
    on_remove: Option<RemoveHook>,
    /// Set once the server around this desk exists.
    on_edit: Mutex<Option<EditHook>>,
    /// Deleted photos, by id: off the list and out of matching, kept for a restore.
    trash: RwLock<BTreeMap<String, (PhotoEntry, Trashed)>>,
    /// Display names by id, as saved in the store.
    names: RwLock<BTreeMap<String, String>>,
    /// Notes and voice clip details (not the audio) by id, as saved in the store.
    notes: RwLock<BTreeMap<String, Note>>,
    /// Where each photo's area came from. Each entry's `area` is the result.
    areas: RwLock<AreaBook>,
    /// One sidecar, name or delete change at a time, so a save can't bring back a
    /// sidecar that a delete has just moved away.
    writes: Mutex<()>,
    /// One read, change and save of a sidecar at a time: a desk save, an approved
    /// suggestion, or a redraw from another photo. Without it, a redraw that read
    /// the lines just before a desk save would save over that save's lines.
    edits: Mutex<()>,
    /// Each photo's row status on the photo list (from validating its sidecar) and
    /// line count, so listing doesn't read and check every sidecar each time.
    /// Forgotten whenever that photo's sidecar is saved, deleted or restored.
    statuses: Mutex<HashMap<String, ListStatus>>,
}

impl State {
    /// The desk over a photo folder and an annotations database file.
    pub fn load(photos: &Path, annotations: &Path, pack: Option<&Path>) -> Result<Self> {
        Self::from_folder(
            Folder::open(photos)?,
            Arc::new(Store::open(annotations)?),
            pack,
        )
    }

    /// Like [`State::load`], over an already opened (possibly merged) folder
    /// and store.
    pub fn from_folder(mut folder: Folder, store: Arc<Store>, pack: Option<&Path>) -> Result<Self> {
        let pack = pack.map(Pack::open).transpose()?;
        let mut book = AreaBook {
            set: store.areas()?,
            ..Default::default()
        };
        for entry in folder.photos.values_mut() {
            let sidecar = store.sidecar(&entry.id).ok().flatten();
            book.place(entry, pack.as_ref(), sidecar.as_ref());
        }
        let mut trash = BTreeMap::new();
        for t in store.trash()? {
            if let Some(entry) = folder.photos.remove(&t.id) {
                trash.insert(t.id.clone(), (entry, t));
            }
        }
        Ok(Self {
            folder: RwLock::new(folder),
            pack,
            facts: Mutex::default(),
            keep_history: false,
            on_save: None,
            on_remove: None,
            trash: RwLock::new(trash),
            names: RwLock::new(store.names()?),
            notes: RwLock::new(store.notes()?),
            store,
            areas: RwLock::new(book),
            writes: Mutex::default(),
            edits: Mutex::default(),
            on_edit: Mutex::default(),
            statuses: Mutex::default(),
        })
    }

    /// Keeps each sidecar's previous version in the store's history on save.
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

    /// Every photo on the desk (deleted ones aren't) with its area's uuid, as
    /// the desk shows it.
    pub fn photo_areas(&self) -> Vec<(String, Option<String>)> {
        self.folder()
            .photos
            .values()
            .map(|e| (e.id.clone(), e.area.as_ref().map(|a| a.uuid.clone())))
            .collect()
    }

    /// The desk photos `crags` can edit, as the help-draw queue on the coverage
    /// page needs them: area, tagged climbs, and climbs with only a start.
    pub fn drawables(&self, crags: &Crags) -> Vec<Drawable> {
        let entries: Vec<PhotoEntry> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .cloned()
            .collect();
        entries
            .into_iter()
            .map(|e| {
                let sidecar = self.read_sidecar(&e.id).ok().flatten();
                let lines = sidecar.map(|s| s.lines).unwrap_or_default();
                Drawable {
                    area: e.area.as_ref().map(|a| a.uuid.clone()),
                    tagged: e.tagged_climbs.iter().map(|t| t.uuid.clone()).collect(),
                    starts: lines
                        .iter()
                        .filter(|l| l.is_start_only())
                        .map(|l| l.climb_uuid.clone())
                        .collect(),
                    drawn: lines
                        .iter()
                        .filter(|l| l.is_drawn())
                        .map(|l| l.climb_uuid.clone())
                        .collect(),
                    captured_at: e.captured_at.clone(),
                    id: e.id,
                }
            })
            .collect()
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
    pub(crate) fn entry_in(&self, id: &str, crags: &Crags) -> Result<PhotoEntry, ApiError> {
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

    /// Taken before `writes` whenever both are held.
    pub(crate) fn lock_edits(&self) -> std::sync::MutexGuard<'_, ()> {
        self.edits.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note(&self, id: &str) -> Note {
        self.notes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .unwrap_or_default()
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
        self.store.sidecar(id).map_err(|e| format!("{e:#}"))
    }

    /// The annotations database.
    pub fn store(&self) -> &Arc<Store> {
        &self.store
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

/// Photos sorted newest first by when they were taken, so new captures top the
/// desk list. Photos with no readable time go last, by id.
fn newest_first(mut photos: Vec<PhotoEntry>) -> Vec<PhotoEntry> {
    photos.sort_by_cached_key(|e| {
        let at = e
            .captured_at
            .as_deref()
            .and_then(folder::parse_rfc3339_millis);
        (std::cmp::Reverse(at), e.id.clone())
    });
    photos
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

/// Ids of the photos deleted on the desk. The server leaves them out of the
/// index it builds at start-up.
pub fn deleted_ids(store: &Store) -> Result<HashSet<String>> {
    Ok(store.trash()?.into_iter().map(|t| t.id).collect())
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
        state.store.source().display(),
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
            &at("/api/photos/{id}/trace"),
            post(crate::trace::trace_segment),
        )
        .route(
            &at("/api/photos/{id}/pieces"),
            get(crate::pieces::desk_pieces),
        )
        .route(
            &at("/api/photos/{id}/pieces/mask"),
            post(crate::pieces::desk_mask),
        )
        .route(
            &at("/api/photos/{id}/annotation"),
            get(get_annotation).put(put_annotation),
        )
        .route(&at("/api/photos/{id}/climbs"), get(photo_climbs))
        .route(&at("/api/photos/{id}/name"), put(put_name))
        .route(&at("/api/photos/{id}/area"), put(put_area))
        .route(&at("/api/photos/{id}/note"), put(put_note))
        .route(&at("/api/photos/{id}/starts"), put(put_starts))
        .route(
            &at("/api/photos/{id}/checks/{climb}"),
            put(put_check).delete(delete_check),
        )
        .route(
            &at("/api/photos/{id}/voice"),
            get(get_voice).put(put_voice).delete(delete_voice),
        )
        .route(&at("/api/areas"), get(list_areas))
        .route(&at("/api/photos/{id}"), axum::routing::delete(delete_photo))
        .route(&at("/api/trash"), get(list_trash))
        .route(&at("/api/trash/{id}/restore"), post(restore_photo))
        .route(&at("/api/climbs"), get(search_climbs))
        .route(&at("/api/climbs/all"), get(all_climbs))
        .route(&at("/api/photos/{id}/origins"), get(photo_origins))
        .route(&at("/api/photos/{id}/confirm"), post(confirm_guesses))
        .route(&at("/api/photos/{id}/carry"), post(carry_lines))
        .route(&at("/api/photos/{id}/history"), get(photo_history))
        .route(&at("/api/lines"), get(find_lines))
        .route(&at("/api/gold"), get(gold_set))
        .route(&at("/api/aliases"), get(list_aliases))
        .route(
            &at("/api/aliases/{local}"),
            put(put_alias).delete(delete_alias),
        )
        .route(&at("/api/lines/{climb}"), get(climb_lines))
        .with_state(state)
}

pub struct ApiError(StatusCode, String);

impl ApiError {
    pub(crate) fn not_found(m: String) -> Self {
        Self(StatusCode::NOT_FOUND, m)
    }
    fn forbidden(m: String) -> Self {
        Self(StatusCode::FORBIDDEN, m)
    }
    fn bad_request(m: String) -> Self {
        Self(StatusCode::BAD_REQUEST, m)
    }
    pub(crate) fn unprocessable(m: impl Into<String>) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, m.into())
    }
    pub(crate) fn internal(e: impl std::fmt::Display) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

type Shared = AxState<Arc<State>>;

/// A photo's list status ("none", "ok", "warnings" or "invalid"), its drawn
/// lines and its start-only lines.
type ListStatus = (&'static str, usize, usize);

/// A desk photo for the help-draw queue (see [`State::drawables`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drawable {
    pub id: String,
    /// The photo's area on the desk.
    pub area: Option<String>,
    /// Climbs tagged on it at capture.
    pub tagged: Vec<String>,
    /// Climbs with only a start on it (one point, tapped at capture).
    pub starts: Vec<String>,
    /// Climbs drawn on it (two points or more).
    pub drawn: Vec<String>,
    pub captured_at: Option<String>,
}

#[derive(Serialize)]
struct PhotoRow {
    #[serde(flatten)]
    entry: PhotoEntry,
    /// The name given on the desk, if any.
    name: Option<String>,
    /// The note typed at the crag or on the desk, if any.
    note: Option<String>,
    /// Its voice clip's details, if it has one (`api/photos/{id}/voice` plays it).
    voice: Option<VoiceInfo>,
    /// How its area was found, when it has one.
    area_from: Option<AreaFrom>,
    /// The account that uploaded it, when known. Photos from before uploaders
    /// were kept, field imports, and uploaders who deleted their data have none.
    /// Only desk users of the photo's crag see this list.
    uploaded_by: Option<String>,
    /// "none" (no sidecar), "ok", "warnings" or "invalid".
    status: &'static str,
    /// Lines drawn (2 points or more).
    lines: usize,
    /// Start-only lines (one point, tapped at the crag): climbs still to draw up from.
    starts: usize,
}

/// The photos in the editor's crags.
async fn list_photos(AxState(st): Shared, scope: Option<Extension<Scope>>) -> Json<Vec<PhotoRow>> {
    let crags = crags(scope);
    // Reads sidecars from SQLite for photos not listed since their last change.
    let rows = tokio::task::spawn_blocking(move || st.photo_rows(&crags))
        .await
        .unwrap_or_default();
    Json(rows)
}

impl State {
    fn photo_rows(&self, crags: &Crags) -> Vec<PhotoRow> {
        let photos: Vec<PhotoEntry> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .cloned()
            .collect();
        let mut uploaders = self.store.uploaders().unwrap_or_else(|e| {
            eprintln!("desk: reading uploaders: {e:#}");
            BTreeMap::new()
        });
        newest_first(photos)
            .into_iter()
            .map(|entry| {
                let (status, lines, starts) = self.status(&entry.id);
                let Note { text, voice } = self.note(&entry.id);
                PhotoRow {
                    uploaded_by: uploaders.remove(&entry.id),
                    name: self.name(&entry.id),
                    note: text,
                    voice,
                    area_from: entry.area.as_ref().and(self.area_from(&entry.id)),
                    entry,
                    status,
                    lines,
                    starts,
                }
            })
            .collect()
    }

    /// Photo `id`'s list status, drawn line count and start-only count, from
    /// the cache or its sidecar.
    fn status(&self, id: &str) -> ListStatus {
        if let Some(&s) = self.statuses().get(id) {
            return s;
        }
        let s = match self.read_sidecar(id) {
            Ok(None) => ("none", 0, 0),
            Err(_) => ("invalid", 0, 0),
            Ok(Some(s)) => {
                let ctx = validate::Context {
                    file_stem: Some(id),
                    photo: None,
                    pack: self.pack.as_ref(),
                };
                let issues = validate::validate(&s, &ctx);
                let status = if validate::has_errors(&issues) {
                    "invalid"
                } else if issues.is_empty() {
                    "ok"
                } else {
                    "warnings"
                };
                let starts = s.lines.iter().filter(|l| l.is_start_only()).count();
                (status, s.lines.len() - starts, starts)
            }
        };
        self.statuses().insert(id.to_string(), s);
        s
    }

    /// Drops photo `id`'s cached list status: its sidecar changed.
    fn forget_status(&self, id: &str) {
        self.statuses().remove(id);
    }

    fn statuses(&self) -> std::sync::MutexGuard<'_, HashMap<String, ListStatus>> {
        self.statuses.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn cached_statuses(&self) -> usize {
        self.statuses().len()
    }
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
    /// The saved version this is (None: nothing saved yet). The page sends it
    /// back with its save, so a save over someone else's newer one is refused.
    version: Option<String>,
}

/// A saved sidecar's version: a short hash of its stored text. Every save stamps
/// a new time, so two saves never share one.
pub fn version_of(json: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(json.as_bytes());
    hash[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The version a save was made from, from its headers: `If-Match: "<version>"`,
/// or `If-None-Match: *` for a photo that had no lines saved. No header (an older
/// page, a script): saved whatever is there, as before.
#[derive(Debug, PartialEq)]
enum Base {
    Any,
    Nothing,
    Version(String),
}

impl Base {
    fn from_headers(h: &HeaderMap) -> Self {
        let text = |name| {
            h.get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .map(str::trim)
        };
        if let Some(v) = text(header::IF_MATCH) {
            let v = v.strip_prefix("W/").unwrap_or(v).trim_matches('"');
            if v != "*" {
                return Base::Version(v.to_string());
            }
        }
        if text(header::IF_NONE_MATCH) == Some("*") {
            return Base::Nothing;
        }
        Base::Any
    }

    fn allows(&self, current: Option<&str>) -> bool {
        match self {
            Base::Any => true,
            Base::Nothing => current.is_none(),
            Base::Version(v) => current.is_some_and(|c| version_of(c) == *v),
        }
    }
}

fn etag(version: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{version}\"")).expect("hex is a valid header")
}

async fn get_annotation(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
    let facts = st.facts(entry)?;
    let text = st
        .store
        .sidecar_json(&id)
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    let Some(text) = text else {
        return Ok(Json(AnnotationOut {
            sidecar: folder::template(entry, &facts),
            saved: false,
            issues: vec![],
            version: None,
        })
        .into_response());
    };
    let sidecar = Sidecar::from_json(&text).map_err(|e| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("existing sidecar can't be read: {e}"),
        )
    })?;
    let ctx = validate::Context {
        file_stem: Some(&id),
        photo: Some(&facts),
        pack: st.pack.as_ref(),
    };
    let issues = validate::validate(&sidecar, &ctx);
    let version = version_of(&text);
    let mut r = Json(AnnotationOut {
        sidecar,
        saved: true,
        issues,
        version: Some(version.clone()),
    })
    .into_response();
    r.headers_mut().insert(header::ETAG, etag(&version));
    Ok(r)
}

#[derive(Serialize)]
struct SaveOut {
    saved: bool,
    issues: Vec<Issue>,
    sidecar: Option<Sidecar>,
    /// The new version, when saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// True when refused because someone saved this photo after the page read it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stale: bool,
}

/// What [`State::save_sidecar`] gives: the saved sidecar and its warnings, or
/// the issues that refused it.
type Checked = Result<Result<(Sidecar, Vec<Issue>), Vec<Issue>>, ApiError>;

/// What a desk save found under the edit lock.
enum Saving {
    /// Someone else saved since the page read it; nothing written.
    Stale,
    Done(Box<Done>),
}

struct Done {
    before: Option<Sidecar>,
    saved: Checked,
    version: Option<String>,
}

async fn put_annotation(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: String,
) -> Result<(StatusCode, Json<SaveOut>), ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let base = Base::from_headers(&headers);
    let methods = match headers.get(LINE_METHODS_HEADER) {
        None => BTreeMap::new(),
        Some(v) => v
            .to_str()
            .map_err(|_| "not text".to_string())
            .and_then(line_methods)
            .map_err(|e| ApiError::bad_request(format!("{LINE_METHODS_HEADER}: {e}")))?,
    };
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
                    version: None,
                    stale: false,
                }),
            ));
        }
    };
    // Off the request thread: the save reads and writes SQLite, may hash the
    // photo, and may wait for another sidecar change to finish.
    let (st2, id2) = (st.clone(), id.clone());
    let saving = tokio::task::spawn_blocking(move || {
        // Held from reading `before` until saved, so a redraw can't slip in between.
        let _edit = st2.lock_edits();
        let text = st2.store.sidecar_json(&id2).ok().flatten();
        if !base.allows(text.as_deref()) {
            return Saving::Stale;
        }
        let before = text.and_then(|t| Sidecar::from_json(&t).ok());
        let saved = st2.save_sidecar(&id2, sidecar);
        let version = match &saved {
            Ok(Ok(_)) => st2
                .store
                .sidecar_json(&id2)
                .ok()
                .flatten()
                .map(|t| version_of(&t)),
            _ => None,
        };
        Saving::Done(Box::new(Done {
            before,
            saved,
            version,
        }))
    })
    .await
    .map_err(ApiError::internal)?;
    let (before, saved, version) = match saving {
        Saving::Stale => {
            return Ok((
                StatusCode::CONFLICT,
                Json(SaveOut {
                    saved: false,
                    issues: vec![Issue {
                        level: Level::Error,
                        at: "(save)".into(),
                        message: "Someone else saved this photo after you opened it. \
                                  Reload it to see their lines; your changes were not saved."
                            .into(),
                    }],
                    sidecar: None,
                    version: None,
                    stale: true,
                }),
            ));
        }
        Saving::Done(done) => {
            let Done {
                before,
                saved,
                version,
            } = *done;
            (before, saved, version)
        }
    };
    match saved {
        Ok(Ok((sidecar, issues))) => {
            let changed = changed_climbs(before.as_ref(), &sidecar);
            let by = actor.map(|Extension(Actor(who))| who);
            st.record_origins(
                &changed
                    .iter()
                    .map(|c| Origin {
                        photo_id: id.clone(),
                        climb_uuid: c.clone(),
                        kind: "drawn".into(),
                        from_photo: None,
                        by: by.clone(),
                        approved_by: None,
                        at: folder::now_rfc3339(),
                        seq: 0,
                        method: Some(method_of(&methods, c)),
                    })
                    .collect::<Vec<_>>(),
            );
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
                    version,
                    stale: false,
                }),
            ))
        }
        Ok(Err(issues)) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(SaveOut {
                saved: false,
                issues,
                sidecar: None,
                version: None,
                stale: false,
            }),
        )),
        Err(e) => Err(e),
    }
}

/// The request header in which the desk says how it made each line it sends:
/// a JSON object from climb uuid to one of [`CLIENT_LINE_METHODS`].
pub const LINE_METHODS_HEADER: &str = "x-line-methods";
/// Most climbs one save can name a method for.
const MAX_LINE_METHODS: usize = 200;

/// Reads a page's claims of how it made each line: `{"<climb uuid>": "snapped"}`.
/// Only the methods a person's own drawing can have; `carried` and `guess` are
/// the server's to set.
pub fn line_methods(text: &str) -> Result<BTreeMap<String, String>, String> {
    if text.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let map: BTreeMap<String, String> =
        serde_json::from_str(text).map_err(|e| format!("not a JSON object of strings: {e}"))?;
    if map.len() > MAX_LINE_METHODS {
        return Err(format!("at most {MAX_LINE_METHODS} climbs"));
    }
    for (climb, m) in &map {
        if climb.is_empty() || climb.len() > 200 {
            return Err("each climb uuid is 1 to 200 characters".into());
        }
        if !CLIENT_LINE_METHODS.contains(&m.as_str()) {
            return Err(format!("{m:?} is not one of {CLIENT_LINE_METHODS:?}"));
        }
    }
    Ok(map)
}

/// How the line for `climb` was made, by the page's word; `hand` when it didn't say.
pub fn method_of(methods: &BTreeMap<String, String>, climb: &str) -> String {
    methods.get(climb).cloned().unwrap_or_else(|| "hand".into())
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
        // A local climb OpenBeta has since listed is saved under its new id.
        self.resolve_aliases(entry, &mut sidecar.lines);
        let ctx = validate::Context {
            file_stem: Some(id),
            photo: Some(&facts),
            pack: self.pack.as_ref(),
        };
        let issues = validate::validate(&sidecar, &ctx);
        if validate::has_errors(&issues) {
            return Ok(Err(issues));
        }
        let _w = self.lock_writes();
        // Deleted while this save was being checked: don't bring its sidecar back.
        self.entry(id)?;
        // A photo with no area may get one from the climbs just drawn on it.
        let inferred = match (&entry.area, &self.pack) {
            (None, Some(pack)) => infer_area(pack, entry, Some(&sidecar)),
            _ => None,
        };
        if let Some((tag, _)) = &inferred {
            sidecar.photo.area_uuid = Some(tag.uuid.clone());
        }
        self.store
            .put_sidecar(id, &sidecar.to_json_pretty(), self.keep_history)
            .map_err(ApiError::internal)?;
        self.forget_status(id);
        if let Some((tag, from)) = inferred {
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
                e.area = Some(tag);
            }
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
        self.update_lines(id, |_| Some(lines))
            .map(|saved| saved.expect("always saves"))
    }

    /// Reads photo `id`'s saved sidecar (`None`: it has none yet), lets `change`
    /// decide its new lines, and saves them, with no other sidecar change in
    /// between. `change` returning `None` saves nothing and gives `Ok(None)`.
    /// The new lines go on the saved sidecar, or on the photo's template.
    #[allow(clippy::type_complexity)]
    pub fn update_lines(
        &self,
        id: &str,
        change: impl FnOnce(Option<&Sidecar>) -> Option<Vec<climbid_engine_topo::format::Line>>,
    ) -> Result<Option<Result<Vec<Issue>, Vec<Issue>>>, String> {
        let _edit = self.lock_edits();
        let current = self.read_sidecar(id).ok().flatten();
        let Some(lines) = change(current.as_ref()) else {
            return Ok(None);
        };
        let mut sidecar = match current {
            Some(s) => s,
            None => {
                let entry = self.entry(id).map_err(|e| e.1)?;
                let facts = self.facts(&entry).map_err(|e| e.1)?;
                folder::template(&entry, &facts)
            }
        };
        sidecar.lines = lines;
        match self.save_sidecar(id, sidecar) {
            Ok(Ok((_, issues))) => Ok(Some(Ok(issues))),
            Ok(Err(issues)) => Ok(Some(Err(issues))),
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

    /// Photo `id`'s hash and its details as the desk has them (the saved
    /// sidecar's, else its template's: where it was taken, its role), while
    /// it's on the desk.
    pub fn photo_hash_and_details(
        &self,
        id: &str,
    ) -> Option<(String, climbid_engine_topo::format::Photo)> {
        let entry = self.entry(id).ok()?;
        let facts = self.facts(&entry).ok()?;
        let photo = match self.read_sidecar(id).ok().flatten() {
            Some(s) => s.photo,
            None => folder::template(&entry, &facts).photo,
        };
        Some((facts.sha256, photo))
    }

    /// The climbs whose line on photo `id` is still an unchecked guess: carried
    /// from another photo when it was added, or left as Identify drew it.
    pub fn guessed_climbs(&self, id: &str) -> std::collections::HashSet<String> {
        self.store
            .origins_of_photo(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|o| GUESSES.contains(&o.kind.as_str()))
            .map(|o| o.climb_uuid)
            .collect()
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
    st.store
        .set_name(&id, name.as_deref())
        .map_err(ApiError::internal)?;
    match &name {
        Some(n) => names.insert(id.clone(), n.clone()),
        None => names.remove(&id),
    };
    Ok(Json(NameOut { id, name }))
}

/// The longest note, in characters: a few sentences about the rock.
pub const MAX_NOTE_CHARS: usize = 1000;
/// The biggest voice clip. A minute of speech is ~250 KB as Opus (Chrome) and
/// ~500 KB as AAC (Safari).
pub const MAX_VOICE_BYTES: usize = 1536 * 1024;
/// The longest voice clip, in ms. The capture page stops recording at 60 s.
pub const MAX_VOICE_MS: i64 = 120_000;
/// The kinds of audio browsers record (MediaRecorder): Chrome and Firefox
/// record WebM or Ogg Opus, Safari MP4 (AAC).
const VOICE_TYPES: &[&str] = &["audio/webm", "audio/ogg", "audio/mp4"];

/// Trims a note and tidies its line breaks; None when nothing is left.
fn clean_note(raw: &str) -> Result<Option<String>, String> {
    let lines: Vec<String> = raw
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let note = lines.join("\n").trim().to_string();
    if note.is_empty() {
        return Ok(None);
    }
    if note.chars().count() > MAX_NOTE_CHARS {
        return Err(format!("a note has at most {MAX_NOTE_CHARS} characters"));
    }
    if note.chars().any(|c| c.is_control() && c != '\n') {
        return Err("a note can't have control characters".into());
    }
    Ok(Some(note))
}

/// The audio's kind from its first bytes, if it's one browsers record.
fn voice_type(audio: &[u8]) -> Option<&'static str> {
    if audio.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("audio/webm")
    } else if audio.starts_with(b"OggS") {
        Some("audio/ogg")
    } else if audio.len() > 8 && &audio[4..8] == b"ftyp" {
        Some("audio/mp4")
    } else {
        None
    }
}

#[derive(Deserialize)]
struct NoteIn {
    /// The new note; empty or missing clears it.
    #[serde(default)]
    note: Option<String>,
}

#[derive(Serialize)]
struct NoteOut {
    id: String,
    note: Option<String>,
    voice: Option<VoiceInfo>,
}

/// Sets what a photo shows in words, typed at the crag (the capture page) or
/// on the desk, or clears it. Lines and matching are untouched.
async fn put_note(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<NoteOut>, ApiError> {
    let input: NoteIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let note = clean_note(input.note.as_deref().unwrap_or("")).map_err(ApiError::unprocessable)?;
    let _w = st.lock_writes();
    st.entry_in(&id, &crags(scope))?;
    let mut notes = st.notes.write().unwrap_or_else(|e| e.into_inner());
    st.store
        .set_note(&id, note.as_deref())
        .map_err(ApiError::internal)?;
    let n = notes.entry(id.clone()).or_default();
    n.text = note.clone();
    let voice = n.voice.clone();
    if n.is_empty() {
        notes.remove(&id);
    }
    Ok(Json(NoteOut { id, note, voice }))
}

/// The most climb starts one photo takes in one request: as many climbs as
/// a capture may tag.
pub const MAX_STARTS: usize = crate::capture::MAX_TARGETS;
/// A climb name's length limit, as for capture tags.
pub const MAX_START_NAME: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartsIn {
    starts: Vec<StartIn>,
}

/// Where one climb starts on the photo, tapped on the capture page.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartIn {
    climb_uuid: String,
    climb_name: String,
    /// `[x, y]` as fractions of the upright photo, like every line point.
    at: [f64; 2],
}

#[derive(Serialize, Debug)]
struct StartsOut {
    id: String,
    /// True when this wrote a new version; false when the photo already had
    /// exactly these starts (a retry).
    saved: bool,
    /// Climbs whose start is now on the photo.
    placed: Vec<String>,
    /// Climbs already drawn on the photo: their line is kept as it is.
    kept: Vec<String>,
    /// Why the server refused, or its warnings.
    issues: Vec<Issue>,
}

/// Puts where climbs start on a photo, tapped on the capture page right after
/// the shot, as start-only lines (one point each, `docs/annotation-format.md`).
/// A climb with no line gets a start; a start-only line moves to the new
/// point; a drawn line is never touched. Other lines stay as they are, and
/// sending the same starts again changes nothing. Starts don't spread to other
/// photos and aren't matched: only drawn lines are.
async fn put_starts(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<(StatusCode, Json<StartsOut>), ApiError> {
    let input: StartsIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let mut starts = input.starts;
    if starts.len() > MAX_STARTS {
        return Err(ApiError::unprocessable(format!(
            "at most {MAX_STARTS} starts per photo"
        )));
    }
    let mut seen = HashSet::new();
    for s in &mut starts {
        s.climb_name = s
            .climb_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if s.climb_name.is_empty() || s.climb_name.chars().count() > MAX_START_NAME {
            return Err(ApiError::unprocessable(format!(
                "each start needs a climb name of 1 to {MAX_START_NAME} characters"
            )));
        }
        if !seen.insert(s.climb_uuid.clone()) {
            return Err(ApiError::unprocessable(format!(
                "{} has two starts; a climb starts in one place",
                s.climb_name
            )));
        }
    }
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let id2 = id.clone();
    let (placed, kept, saved) = tokio::task::spawn_blocking(move || {
        let mut placed = Vec::new();
        let mut kept = Vec::new();
        let saved = st2.update_lines(&id2, |current| {
            let before = current.map(|s| s.lines.clone()).unwrap_or_default();
            let mut lines = before.clone();
            for s in &starts {
                match lines.iter_mut().find(|l| l.climb_uuid == s.climb_uuid) {
                    Some(l) if l.is_drawn() => kept.push(s.climb_uuid.clone()),
                    Some(l) => {
                        l.points = vec![s.at];
                        placed.push(s.climb_uuid.clone());
                    }
                    None => {
                        lines.push(climbid_engine_topo::format::Line::start_only(
                            &s.climb_uuid,
                            &s.climb_name,
                            s.at,
                        ));
                        placed.push(s.climb_uuid.clone());
                    }
                }
            }
            (lines != before).then_some(lines)
        });
        (placed, kept, saved)
    })
    .await
    .map_err(ApiError::internal)?;
    let out = |saved, issues| StartsOut {
        id: id.clone(),
        saved,
        placed: placed.clone(),
        kept: kept.clone(),
        issues,
    };
    match saved.map_err(ApiError::internal)? {
        None => Ok((StatusCode::OK, Json(out(false, vec![])))),
        Some(Ok(issues)) => Ok((StatusCode::OK, Json(out(true, issues)))),
        Some(Err(issues)) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(StartsOut {
                placed: vec![],
                kept: vec![],
                ..out(false, issues)
            }),
        )),
    }
}

#[derive(Deserialize)]
struct PickIn {
    from: [f64; 2],
    to: [f64; 2],
}

#[derive(Deserialize)]
struct CarryIn {
    /// The photo to carry lines from.
    from: String,
    /// Matching spots, as fractions of each photo shown upright.
    picks: Vec<PickIn>,
    /// Only these climbs; every drawn line on `from` when absent.
    #[serde(default)]
    climbs: Option<Vec<String>>,
}

#[derive(Serialize, Debug)]
struct CarryOut {
    /// Climbs now on the photo as guesses.
    carried: Vec<String>,
    /// Climbs that would land (mostly) off the photo.
    unplaced: Vec<String>,
    /// Climbs the photo has a line for already, left as they are.
    skipped: Vec<String>,
}

/// Carries lines from photo `from` onto photo `id` by matching spots a person
/// tapped on both, for when the matcher can't pair them. The lines arrive as
/// guesses (dotted, they don't spread until checked), only for climbs `id`
/// doesn't have a line for yet.
async fn carry_lines(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<CarryOut>, ApiError> {
    use climbid_engine_matcher::canonical::{Carried, carry_by_picks};
    let input: CarryIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    if input.from == id {
        return Err(ApiError::unprocessable(
            "pick another photo to carry lines from",
        ));
    }
    let crags = crags(scope);
    st.entry_in(&id, &crags)?;
    st.entry_in(&input.from, &crags)?;
    let by = actor.map(|Extension(Actor(who))| who);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let from = input.from;
        let source = st2.read_sidecar(&from).map_err(ApiError::internal)?;
        let drawn: Vec<&climbid_engine_topo::format::Line> = source
            .iter()
            .flat_map(|s| s.lines.iter())
            .filter(|l| l.points.len() >= 2)
            .collect();
        if drawn.is_empty() {
            return Err(ApiError::unprocessable(format!(
                "{from} has no lines to carry"
            )));
        }
        let lines: Vec<&climbid_engine_topo::format::Line> = match &input.climbs {
            None => drawn,
            Some(want) => {
                if let Some(c) = want
                    .iter()
                    .find(|c| !drawn.iter().any(|l| &l.climb_uuid == *c))
                {
                    return Err(ApiError::unprocessable(format!(
                        "{from} has no line for {c}"
                    )));
                }
                drawn
                    .into_iter()
                    .filter(|l| want.contains(&l.climb_uuid))
                    .collect()
            }
        };
        let size = |s: &Sidecar| (f64::from(s.photo.width), f64::from(s.photo.height));
        let from_size = source.as_ref().map(size).expect("has lines");
        // A held-out test photo (the gold set) keeps only lines a person drew on it.
        if st2
            .photo_hash_and_details(&id)
            .is_some_and(|(_, p)| p.role != climbid_engine_topo::format::Role::Reference)
        {
            return Err(ApiError::unprocessable(format!(
                "{id} is a test photo; draw its lines by hand so they can score Identify"
            )));
        }
        let target = st2.entry(&id)?;
        let facts = st2.facts(&target)?;
        let to_size = (f64::from(facts.width), f64::from(facts.height));
        let picks: Vec<([f64; 2], [f64; 2])> = input.picks.iter().map(|p| (p.from, p.to)).collect();
        let carried = carry_by_picks(&lines, from_size, to_size, &picks)
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
        let mut out = CarryOut {
            carried: vec![],
            unplaced: vec![],
            skipped: vec![],
        };
        let saved = st2
            .update_lines(&id, |current| {
                let mut keep: Vec<climbid_engine_topo::format::Line> = current
                    .map(|s| {
                        s.lines
                            .iter()
                            .filter(|l| l.points.len() >= 2)
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                for (src, c) in lines.iter().zip(&carried) {
                    let uuid = src.climb_uuid.clone();
                    if keep.iter().any(|l| l.climb_uuid == uuid) {
                        out.skipped.push(uuid);
                        continue;
                    }
                    match c {
                        Carried::Redrawn(l) => {
                            keep.push(l.clone());
                            out.carried.push(uuid);
                        }
                        Carried::Unplaced => out.unplaced.push(uuid),
                    }
                }
                (!out.carried.is_empty()).then_some(keep)
            })
            .map_err(ApiError::internal)?;
        match saved {
            None | Some(Ok(_)) => {}
            Some(Err(issues)) => {
                return Err(ApiError::unprocessable(
                    issues
                        .iter()
                        .filter(|i| i.level == Level::Error)
                        .map(|i| format!("{}: {}", i.at, i.message))
                        .collect::<Vec<_>>()
                        .join("; "),
                ));
            }
        }
        let at = folder::now_rfc3339();
        st2.record_origins(
            &out.carried
                .iter()
                .map(|c| Origin {
                    photo_id: id.clone(),
                    climb_uuid: c.clone(),
                    kind: "guess".into(),
                    from_photo: Some(from.clone()),
                    by: by.clone(),
                    approved_by: None,
                    at: at.clone(),
                    seq: 0,
                    method: Some("manual_aligned".into()),
                })
                .collect::<Vec<_>>(),
        );
        Ok(Json(out))
    })
    .await
    .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
struct ConfirmIn {
    climbs: Vec<String>,
}

#[derive(Serialize)]
struct ConfirmOut {
    confirmed: Vec<String>,
}

/// At most this many climbs in one confirm.
const MAX_CONFIRM: usize = 200;

/// Marks guessed lines on a photo as right, as they are: from now on they count
/// like lines drawn here, so they spread to the wall's other photos (as a desk
/// save of a moved line does). Every climb must have a guessed line on the
/// photo; otherwise nothing is confirmed.
async fn confirm_guesses(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<ConfirmOut>, ApiError> {
    let input: ConfirmIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let mut climbs = input.climbs;
    climbs.sort();
    climbs.dedup();
    if climbs.is_empty() || climbs.len() > MAX_CONFIRM {
        return Err(ApiError::unprocessable(format!(
            "climbs: give 1 to {MAX_CONFIRM} climbs"
        )));
    }
    st.entry_in(&id, &crags(scope))?;
    let by = actor.map(|Extension(Actor(who))| who);
    let (st2, id2) = (st.clone(), id.clone());
    let confirmed = tokio::task::spawn_blocking(move || {
        // No save can slip in between checking the guesses and confirming them.
        let _edit = st2.lock_edits();
        let sidecar = st2.read_sidecar(&id2).map_err(ApiError::internal)?;
        let guessed = st2.guessed_climbs(&id2);
        for c in &climbs {
            let drawn = sidecar.as_ref().is_some_and(|s| {
                s.lines
                    .iter()
                    .any(|l| &l.climb_uuid == c && l.points.len() >= 2)
            });
            if !drawn {
                return Err(ApiError::not_found(format!(
                    "{id2} has no saved line for {c}"
                )));
            }
            if !guessed.contains(c) {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("{c} on {id2} isn't a guess; it counts already"),
                ));
            }
        }
        let at = folder::now_rfc3339();
        // Unlike a save's origins, this is the whole change: a failure is an error.
        st2.store
            .set_origins(
                &climbs
                    .iter()
                    .map(|c| Origin {
                        photo_id: id2.clone(),
                        climb_uuid: c.clone(),
                        kind: "confirmed".into(),
                        from_photo: None,
                        by: by.clone(),
                        approved_by: None,
                        at: at.clone(),
                        seq: 0,
                        // Confirming doesn't move the line: it keeps the method it was made by.
                        method: None,
                    })
                    .collect::<Vec<_>>(),
            )
            .map_err(ApiError::internal)?;
        Ok(climbs)
    })
    .await
    .map_err(ApiError::internal)??;
    let hook = st.on_edit.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(hook) = hook {
        hook(id, confirmed.clone());
    }
    Ok(Json(ConfirmOut { confirmed }))
}

#[derive(Deserialize)]
struct VoiceQuery {
    /// The clip's length in ms, as the recorder measured it.
    #[serde(default)]
    ms: Option<i64>,
}

/// Keeps a voice clip about the photo, replacing any earlier one. The body is
/// the audio as recorded, with its `Content-Type`.
async fn put_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<VoiceQuery>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<NoteOut>, ApiError> {
    if body.len() > MAX_VOICE_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("a voice clip is at most {} KB", MAX_VOICE_BYTES / 1024),
        ));
    }
    let said = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let mime = voice_type(&body).ok_or_else(|| {
        ApiError::unprocessable(
            "a voice clip must be WebM, Ogg or MP4 audio, as browsers record it",
        )
    })?;
    // The bytes decide; the header only has to agree on being audio.
    if !said.is_empty()
        && !said.starts_with("audio/")
        && said != "video/webm"
        && said != "video/mp4"
    {
        return Err(ApiError::unprocessable(format!(
            "Content-Type {said} isn't audio; send one of {VOICE_TYPES:?}"
        )));
    }
    let ms = q.ms.unwrap_or(0);
    if !(0..=MAX_VOICE_MS).contains(&ms) {
        return Err(ApiError::unprocessable(format!(
            "ms must be between 0 and {MAX_VOICE_MS}"
        )));
    }
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || -> Result<NoteOut, ApiError> {
        let st = st2;
        let _w = st.lock_writes();
        st.entry_in(&id, &crags(scope))?;
        let mut notes = st.notes.write().unwrap_or_else(|e| e.into_inner());
        let voice = st
            .store
            .set_voice(&id, Some((mime, ms, &body)))
            .map_err(ApiError::internal)?;
        let n = notes.entry(id.clone()).or_default();
        n.voice = voice.clone();
        Ok(NoteOut {
            note: n.text.clone(),
            id,
            voice,
        })
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(out))
}

/// Plays a photo's voice clip.
async fn get_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let id2 = id.clone();
    let clip = tokio::task::spawn_blocking(move || st2.store.voice(&id2))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    let (mime, bytes) =
        clip.ok_or_else(|| ApiError::not_found(format!("{id} has no voice clip")))?;
    let mime = VOICE_TYPES
        .iter()
        .find(|t| **t == mime)
        .copied()
        .unwrap_or("application/octet-stream");
    Ok((
        [(header::CONTENT_TYPE, HeaderValue::from_static(mime))],
        bytes,
    )
        .into_response())
}

/// Removes a photo's voice clip; its typed note stays.
async fn delete_voice(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<NoteOut>, ApiError> {
    let _w = st.lock_writes();
    st.entry_in(&id, &crags(scope))?;
    let mut notes = st.notes.write().unwrap_or_else(|e| e.into_inner());
    st.store.set_voice(&id, None).map_err(ApiError::internal)?;
    let note = notes.get(&id).and_then(|n| n.text.clone());
    match notes.get_mut(&id) {
        Some(n) if n.text.is_some() => n.voice = None,
        _ => {
            notes.remove(&id);
        }
    }
    Ok(Json(NoteOut {
        id,
        note,
        voice: None,
    }))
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
    // One transaction: the sidecar moves into the trash record.
    let who = actor.map(|Extension(Actor(who))| who);
    let record = st
        .store
        .trash_photo(&id, &folder::now_rfc3339(), who)
        .map_err(ApiError::internal)?;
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
    st.forget_status(&id);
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
            deleted_by: climbid_engine_topo::db::email_of(&t.deleted_by).map(String::from),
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
    // One transaction: the sidecar comes back as it was and the record goes.
    st.store.restore_photo(&id).map_err(ApiError::internal)?;
    st.forget_status(&id);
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
        st.store
            .set_area(&id, area.as_deref())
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

// ---- Where lines came from ----

/// Kinds of origin that are a line someone drew themselves: the newest of these
/// is the climb's current line, which the other photos follow.
const SOURCES: [&str; 3] = ["drawn", "suggested", "confirmed"];

/// Origin kinds of a line nobody has checked yet: `guess` (carried onto a new
/// photo from a matching one) and `identify` (Identify's guess on a suggested
/// photo). They never spread, and are never carried onto another new photo.
pub const GUESSES: [&str; 2] = ["guess", "identify"];

/// One photo's line for a climb, and where it came from.
#[derive(Serialize, Debug, Clone)]
pub struct LineOrigin {
    pub photo_id: String,
    /// The photo's name on the desk.
    pub photo_name: String,
    pub climb_uuid: String,
    /// `newest` (the climb's newest drawn line is on this photo), `in_sync`
    /// (redrawn from the newest), `behind` (redrawn from an older line),
    /// `own_line` (couldn't be redrawn from a newer line, kept its own),
    /// `older` (drawn here before the newest), `guess` (Identify's guess, left
    /// as it was), `kept` (couldn't be redrawn, kept and flagged because it's the
    /// photo's only line), `set_aside` (couldn't be redrawn, taken off the photo),
    /// `untracked` (drawn before lines' origins were recorded).
    pub status: &'static str,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginOut>,
    /// When the line was confirmed standing at the base of the climb, if it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckOut>,
    /// The photo with the climb's newest drawn line, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_photo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_name: Option<String>,
}

/// A line's latest check at the crag.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct CheckOut {
    /// `YYYY-MM-DD`, the checker's own day.
    pub checked_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// False when the line has changed since (redrawn, carried, moved), so the
    /// check was of an older line.
    pub current: bool,
}

impl CheckOut {
    fn of(c: &Check, line: &climbid_engine_topo::format::Line) -> Self {
        Self {
            checked_on: c.checked_on.clone(),
            by: climbid_engine_topo::db::email_of(&c.by).map(String::from),
            current: c.line_hash == line_hash(line),
        }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct OriginOut {
    pub kind: String,
    /// How the line was made (see `store::LINE_METHODS`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_photo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    pub at: String,
}

impl State {
    /// Records where lines came from. A failure is logged: the lines themselves
    /// are saved already.
    pub fn record_origins(&self, rows: &[Origin]) {
        if let Err(e) = self.store.set_origins(rows) {
            eprintln!("line origins: {e:#}");
        }
    }

    /// What the desk calls photo `id`: its name, else its area, else its file.
    fn display_name(&self, id: &str) -> String {
        if let Some(n) = self.name(id) {
            return n;
        }
        match self.folder().photos.get(id) {
            Some(e) => e
                .area
                .as_ref()
                .map_or_else(|| e.rel.clone(), |a| a.name.clone()),
            None => id.to_string(),
        }
    }

    /// Whether photo `id` is on the desk with a drawn line for `climb`.
    fn has_line(&self, id: &str, climb: &str) -> bool {
        self.folder().photos.contains_key(id)
            && self.read_sidecar(id).ok().flatten().is_some_and(|s| {
                s.lines
                    .iter()
                    .any(|l| l.climb_uuid == climb && l.points.len() >= 2)
            })
    }

    /// The climb's newest line drawn by someone (on the desk, or after Identify)
    /// that is still on its photo.
    fn newest_source<'a>(&self, rows: &'a [Origin]) -> Option<&'a Origin> {
        rows.iter()
            .filter(|o| SOURCES.contains(&o.kind.as_str()))
            .find(|o| self.has_line(&o.photo_id, &o.climb_uuid))
    }

    fn origin_out(&self, o: &Origin) -> OriginOut {
        OriginOut {
            kind: o.kind.clone(),
            method: o.method.clone(),
            from_photo: o.from_photo.clone(),
            from_name: o.from_photo.as_deref().map(|p| self.display_name(p)),
            by: climbid_engine_topo::db::email_of(&o.by).map(String::from),
            approved_by: climbid_engine_topo::db::email_of(&o.approved_by).map(String::from),
            at: o.at.clone(),
        }
    }

    /// Where photo `photo`'s line for the climb came from, given what's recorded
    /// for the climb (`rows`, newest first) and whether the photo has the line.
    fn line_origin(&self, photo: &str, rows: &[Origin], has_line: bool) -> Option<LineOrigin> {
        let newest = self.newest_source(rows);
        let own = rows.iter().find(|o| o.photo_id == photo);
        let status = match (has_line, own) {
            (false, Some(o)) if o.kind == "set_aside" => "set_aside",
            (false, _) => return None,
            (true, _) if newest.is_some_and(|n| n.photo_id == photo) => "newest",
            (true, None) => "untracked",
            (true, Some(o)) => match o.kind.as_str() {
                "redrawn" => match newest {
                    Some(n) if o.from_photo.as_deref() == Some(&n.photo_id) && o.seq > n.seq => {
                        "in_sync"
                    }
                    None => "in_sync",
                    _ => "behind",
                },
                "own" => "own_line",
                "kept" => "kept",
                "identify" | "guess" => "guess",
                _ => "older",
            },
        };
        let climb = rows
            .first()
            .map(|o| o.climb_uuid.clone())
            .unwrap_or_default();
        Some(LineOrigin {
            photo_id: photo.to_string(),
            photo_name: self.display_name(photo),
            climb_uuid: climb,
            status,
            origin: own.map(|o| self.origin_out(o)),
            check: None,
            newest_photo: newest.map(|n| n.photo_id.clone()),
            newest_name: newest.map(|n| self.display_name(&n.photo_id)),
        })
    }

    /// Where each line on photo `id` came from, in the sidecar's order.
    pub fn photo_origins(&self, id: &str) -> Vec<LineOrigin> {
        let Some(sidecar) = self.read_sidecar(id).ok().flatten() else {
            return vec![];
        };
        let checks = self.store.checks_of_photo(id).unwrap_or_default();
        sidecar
            .lines
            .iter()
            .filter(|l| l.points.len() >= 2)
            .filter_map(|l| {
                let rows = self
                    .store
                    .origins_of_climb(&l.climb_uuid)
                    .unwrap_or_default();
                let mut o = self.line_origin(id, &rows, true)?;
                o.climb_uuid = l.climb_uuid.clone();
                o.check = checks.get(&l.climb_uuid).map(|c| CheckOut::of(c, l));
                Some(o)
            })
            .collect()
    }

    /// Every photo in `crags` with a line for `climb` (or one set aside), the
    /// newest first, then in step with it, then the rest.
    pub fn climb_origins(&self, climb: &str, crags: &Crags) -> Vec<LineOrigin> {
        let rows = self.store.origins_of_climb(climb).unwrap_or_default();
        let photos: Vec<String> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .map(|e| e.id.clone())
            .collect();
        let mut out: Vec<LineOrigin> = photos
            .iter()
            .filter_map(|p| {
                let mut o = self.line_origin(p, &rows, self.has_line(p, climb))?;
                o.climb_uuid = climb.to_string();
                Some(o)
            })
            .collect();
        let rank = |s: &str| match s {
            "newest" => 0,
            "in_sync" => 1,
            "set_aside" => 3,
            _ => 2,
        };
        out.sort_by(|a, b| {
            (rank(a.status), &a.photo_name, &a.photo_id).cmp(&(
                rank(b.status),
                &b.photo_name,
                &b.photo_id,
            ))
        });
        out
    }
}

async fn photo_origins(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<Vec<LineOrigin>>, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || Json(st2.photo_origins(&id)))
        .await
        .map_err(ApiError::internal)
}

// ---- The gold test set ----

/// One formation's part of the gold test set: held-out test photos whose lines
/// a person drew, the only honest way to score lines the system makes.
#[derive(Serialize, Debug, PartialEq)]
pub struct GoldArea {
    /// None: photos with no area yet.
    pub area_uuid: Option<String>,
    pub area_name: Option<String>,
    /// Reference photos with lines (what Identify matches against).
    pub references: usize,
    /// Test photos, with lines or not yet.
    pub test_photos: usize,
    /// Test photos with at least one line a person drew.
    pub gold_photos: usize,
    /// Lines on test photos that a person drew.
    pub gold_lines: usize,
    /// Lines on test photos that weren't (carried or guessed), so don't score anything.
    pub not_gold_lines: usize,
}

/// How many gold photos a formation should have: from two visits, so one
/// day's light isn't the whole test.
pub const GOLD_PER_AREA: usize = 2;

#[derive(Serialize, Debug)]
pub struct GoldOut {
    pub per_area: usize,
    /// Formations short of [`GOLD_PER_AREA`] gold photos first, then by name.
    pub areas: Vec<GoldArea>,
}

impl State {
    /// The gold test set in `crags`, by formation.
    pub fn gold_set(&self, crags: &Crags) -> GoldOut {
        let mut by_area: BTreeMap<Option<String>, GoldArea> = BTreeMap::new();
        let photos: Vec<PhotoEntry> = self
            .folder()
            .photos
            .values()
            .filter(|e| self.check_area(e, crags).is_ok())
            .cloned()
            .collect();
        for e in photos {
            let Some(sc) = self.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            let key = e.area.as_ref().map(|a| a.uuid.clone());
            let row = by_area.entry(key.clone()).or_insert_with(|| GoldArea {
                area_uuid: key,
                area_name: e.area.as_ref().map(|a| a.name.clone()),
                references: 0,
                test_photos: 0,
                gold_photos: 0,
                gold_lines: 0,
                not_gold_lines: 0,
            });
            let drawn: Vec<_> = sc.lines.iter().filter(|l| l.points.len() >= 2).collect();
            match sc.photo.role {
                climbid_engine_topo::format::Role::Reference => {
                    if !drawn.is_empty() {
                        row.references += 1;
                    }
                }
                climbid_engine_topo::format::Role::Test => {
                    row.test_photos += 1;
                    let origins: HashMap<String, Origin> = self
                        .store
                        .origins_of_photo(&e.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|o| (o.climb_uuid.clone(), o))
                        .collect();
                    let gold = drawn
                        .iter()
                        .filter(|l| origins.get(&l.climb_uuid).is_none_or(Origin::by_a_person))
                        .count();
                    row.gold_lines += gold;
                    row.not_gold_lines += drawn.len() - gold;
                    if gold > 0 {
                        row.gold_photos += 1;
                    }
                }
            }
        }
        let mut areas: Vec<GoldArea> = by_area.into_values().collect();
        areas.sort_by(|a, b| {
            (a.gold_photos >= GOLD_PER_AREA, &a.area_name, &a.area_uuid).cmp(&(
                b.gold_photos >= GOLD_PER_AREA,
                &b.area_name,
                &b.area_uuid,
            ))
        });
        GoldOut {
            per_area: GOLD_PER_AREA,
            areas,
        }
    }
}

async fn gold_set(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Result<Json<GoldOut>, ApiError> {
    let crags = crags(scope);
    tokio::task::spawn_blocking(move || Json(st.gold_set(&crags)))
        .await
        .map_err(ApiError::internal)
}

// ---- Local climbs that appeared in OpenBeta ----

/// The area an alias to `climb` reaches: the parent of the climb's own area
/// (its formation's crag), so a `local:` slug that happens to repeat on another
/// crag is left alone there.
fn alias_reach(pack: &Pack, climb: &Climb) -> String {
    pack.areas
        .get(&climb.area_uuid)
        .and_then(|a| a.parent_uuid.clone())
        .unwrap_or_else(|| climb.area_uuid.clone())
}

impl State {
    /// The OpenBeta climb a `local:` climb on photo `entry` now is, if an alias
    /// says so and the photo is on that climb's crag.
    fn alias_for<'a>(
        &'a self,
        aliases: &BTreeMap<String, Alias>,
        entry: &PhotoEntry,
        local: &str,
    ) -> Option<&'a Climb> {
        let pack = self.pack.as_ref()?;
        let climb = pack.climbs.get(&aliases.get(local)?.climb_uuid)?;
        let area = entry.area.as_ref()?;
        pack.area_within(&area.uuid, &alias_reach(pack, climb))
            .then_some(climb)
    }

    /// Renames lines for `local:` climbs that have an alias to their OpenBeta
    /// id and name. A line whose new id is already on the photo stays as it is.
    fn resolve_aliases(&self, entry: &PhotoEntry, lines: &mut [climbid_engine_topo::format::Line]) {
        if !lines.iter().any(|l| l.climb_uuid.starts_with("local:")) {
            return;
        }
        let Ok(aliases) = self.store.aliases() else {
            return;
        };
        for i in 0..lines.len() {
            let Some(climb) = self.alias_for(&aliases, entry, &lines[i].climb_uuid) else {
                continue;
            };
            if lines.iter().any(|l| l.climb_uuid == climb.uuid) {
                continue;
            }
            lines[i].climb_uuid = climb.uuid.clone();
            lines[i].climb_name = climb.name.clone();
        }
    }
}

/// A `local:` climb drawn on photos, and OpenBeta climbs it might now be.
#[derive(Serialize, Debug)]
struct LocalClimb {
    local_uuid: String,
    name: String,
    /// Photos in the editor's crags with a line for it.
    photos: usize,
    /// Pack climbs of the same name on the same crag.
    candidates: Vec<CandidateOut>,
}

#[derive(Serialize, Debug)]
struct CandidateOut {
    climb_uuid: String,
    name: String,
    area_name: Option<String>,
    grade: Option<String>,
}

#[derive(Serialize, Debug)]
struct AliasesOut {
    aliases: Vec<Alias>,
    /// Local climbs still drawn on photos, with likely OpenBeta matches.
    local: Vec<LocalClimb>,
}

/// Letters and digits only, lower case: "Pedestal  Crack!" and "pedestal crack" match.
fn same_name(a: &str, b: &str) -> bool {
    let k = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    !k(a).is_empty() && k(a) == k(b)
}

async fn list_aliases(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Result<Json<AliasesOut>, ApiError> {
    let crags = crags(scope);
    tokio::task::spawn_blocking(move || {
        let aliases = st.store.aliases().map_err(ApiError::internal)?;
        let mut local: BTreeMap<String, LocalClimb> = BTreeMap::new();
        let mut areas_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let photos: Vec<PhotoEntry> = st
            .folder()
            .photos
            .values()
            .filter(|e| st.check_area(e, &crags).is_ok())
            .cloned()
            .collect();
        for e in photos {
            let Some(sc) = st.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            for l in sc
                .lines
                .iter()
                .filter(|l| l.climb_uuid.starts_with("local:"))
            {
                let row = local
                    .entry(l.climb_uuid.clone())
                    .or_insert_with(|| LocalClimb {
                        local_uuid: l.climb_uuid.clone(),
                        name: l.climb_name.clone(),
                        photos: 0,
                        candidates: vec![],
                    });
                row.photos += 1;
                if let Some(a) = &e.area {
                    areas_of
                        .entry(l.climb_uuid.clone())
                        .or_default()
                        .push(a.uuid.clone());
                }
            }
        }
        if let Some(pack) = &st.pack {
            for row in local.values_mut() {
                let areas = areas_of.get(&row.local_uuid).cloned().unwrap_or_default();
                let mut c: Vec<CandidateOut> = pack
                    .climbs
                    .values()
                    .filter(|c| same_name(&c.name, &row.name))
                    .filter(|c| {
                        let reach = alias_reach(pack, c);
                        areas.iter().any(|a| pack.area_within(a, &reach))
                    })
                    .filter(|c| crags.allows(Some(pack), Some(&c.area_uuid)))
                    .map(|c| CandidateOut {
                        climb_uuid: c.uuid.clone(),
                        name: c.name.clone(),
                        area_name: pack.areas.get(&c.area_uuid).map(|a| a.name.clone()),
                        grade: c.grade.clone(),
                    })
                    .collect();
                c.sort_by(|a, b| a.climb_uuid.cmp(&b.climb_uuid));
                row.candidates = c;
            }
        }
        // Only aliases this editor could have set: to climbs on their crags.
        let aliases = aliases
            .into_values()
            .filter(|a| {
                st.pack
                    .as_ref()
                    .and_then(|p| p.climbs.get(&a.climb_uuid))
                    .is_some_and(|c| crags.allows(st.pack.as_ref(), Some(&c.area_uuid)))
            })
            .collect();
        Ok(Json(AliasesOut {
            aliases,
            local: local.into_values().collect(),
        }))
    })
    .await
    .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasIn {
    /// The OpenBeta climb UUID the local climb turned out to be.
    climb_uuid: String,
}

#[derive(Serialize, Debug)]
struct AliasSet {
    alias: Alias,
    /// Photos whose lines moved to the OpenBeta id.
    moved: Vec<String>,
    /// Photos that already had a line under the OpenBeta id, so kept the local one.
    both: Vec<String>,
}

/// Records that `local` is OpenBeta's `climb_uuid` and moves its lines on that
/// climb's crag over to the new id (each a normal save, kept in history).
async fn put_alias(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(local): UrlPath<String>,
    body: String,
) -> Result<Json<AliasSet>, ApiError> {
    let input: AliasIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    if !local.starts_with("local:") || local.len() <= "local:".len() || local.len() > 200 {
        return Err(ApiError::unprocessable(
            "only a local: climb can have an alias",
        ));
    }
    let pack = st
        .pack
        .as_ref()
        .ok_or_else(|| ApiError::unprocessable("this desk has no pack to check climbs against"))?;
    let climb = pack.climbs.get(&input.climb_uuid).cloned().ok_or_else(|| {
        ApiError::unprocessable(format!("{} is not a climb in the pack", input.climb_uuid))
    })?;
    let crags = crags(scope);
    if !crags.allows(Some(pack), Some(&climb.area_uuid)) {
        return Err(ApiError::forbidden(format!(
            "{} isn't on one of your crags",
            climb.name
        )));
    }
    let alias = Alias {
        local_uuid: local,
        climb_uuid: climb.uuid.clone(),
        by: actor.map(|Extension(Actor(who))| who),
        at: folder::now_rfc3339(),
    };
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        st2.store.set_alias(&alias).map_err(ApiError::internal)?;
        let photos: Vec<PhotoEntry> = st2.folder().photos.values().cloned().collect();
        let (mut moved, mut both) = (vec![], vec![]);
        for e in photos {
            let Some(sc) = st2.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            if !sc.lines.iter().any(|l| l.climb_uuid == alias.local_uuid) {
                continue;
            }
            let aliases = st2.store.aliases().map_err(ApiError::internal)?;
            if st2.alias_for(&aliases, &e, &alias.local_uuid).is_none() {
                continue; // another crag's climb of the same slug
            }
            if sc.lines.iter().any(|l| l.climb_uuid == alias.climb_uuid) {
                both.push(e.id.clone());
                continue;
            }
            // The save maps the local line to the new id (resolve_aliases).
            match st2.update_lines(&e.id, |cur| cur.map(|s| s.lines.clone())) {
                Ok(Some(Ok(_))) => {
                    st2.store
                        .move_climb_records(&e.id, &alias.local_uuid, &alias.climb_uuid)
                        .map_err(ApiError::internal)?;
                    moved.push(e.id.clone());
                }
                Ok(Some(Err(issues))) => {
                    eprintln!("alias {}: {} refused: {issues:?}", alias.local_uuid, e.id)
                }
                Ok(None) => {}
                Err(err) => eprintln!("alias {}: {}: {err}", alias.local_uuid, e.id),
            }
        }
        eprintln!(
            "alias {} -> {}: {} photo(s) moved, {} had both",
            alias.local_uuid,
            alias.climb_uuid,
            moved.len(),
            both.len()
        );
        Ok(Json(AliasSet { alias, moved, both }))
    })
    .await
    .map_err(ApiError::internal)?
}

/// Forgets an alias set by mistake. Lines already moved stay; draw or rename
/// them on the desk to undo.
async fn delete_alias(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(local): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    let crags = crags(scope);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let aliases = st2.store.aliases().map_err(ApiError::internal)?;
        let Some(a) = aliases.get(&local) else {
            return Ok(StatusCode::NOT_FOUND);
        };
        let theirs = st2
            .pack
            .as_ref()
            .and_then(|p| p.climbs.get(&a.climb_uuid))
            .is_some_and(|c| crags.allows(st2.pack.as_ref(), Some(&c.area_uuid)));
        if !theirs {
            return Err(ApiError::forbidden(format!(
                "{local}'s climb isn't on one of your crags"
            )));
        }
        st2.store.remove_alias(&local).map_err(ApiError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(ApiError::internal)?
}

// ---- Lines checked at the crag ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckIn {
    /// `YYYY-MM-DD`: the day, on the checker's own phone, they stood at the base.
    checked_on: String,
}

/// Whether `d` is a real `YYYY-MM-DD` day from 2020 on.
fn is_day(d: &str) -> bool {
    let b = d.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let t = &d[r];
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())
            .flatten()
    };
    let (Some(y), Some(m), Some(day)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    y >= 2020 && (1..=days).contains(&day)
}

/// Checks a `checked_on` day: real, from 2020, and no later than tomorrow in
/// UTC (a phone east of UTC is already a day ahead).
pub fn check_day(d: &str, now_secs: i64) -> Result<(), String> {
    if !is_day(d) {
        return Err("checked_on must be a real day, YYYY-MM-DD, from 2020 on".into());
    }
    let tomorrow = folder::rfc3339(now_secs + 86_400);
    if d > &tomorrow[..10] {
        return Err("checked_on can't be in the future".into());
    }
    Ok(())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Marks photo `id`'s saved line for `climb` as checked standing at the crag on
/// `checked_on`, replacing an earlier check. The line must be saved with two
/// points or more; the check is of the line as it is now.
async fn put_check(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath((id, climb)): UrlPath<(String, String)>,
    body: String,
) -> Result<Json<CheckOut>, ApiError> {
    let input: CheckIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    check_day(&input.checked_on, now_secs()).map_err(ApiError::unprocessable)?;
    st.entry_in(&id, &crags(scope))?;
    let by = actor.map(|Extension(Actor(who))| who);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        // No save can change the line between reading it and recording the check.
        let _edit = st2.lock_edits();
        let sidecar = st2.read_sidecar(&id).map_err(ApiError::internal)?;
        let line = sidecar
            .as_ref()
            .and_then(|s| {
                s.lines
                    .iter()
                    .find(|l| l.climb_uuid == climb && l.points.len() >= 2)
            })
            .ok_or_else(|| {
                ApiError::not_found(format!("{id} has no saved line for {climb}; save it first"))
            })?;
        let check = Check {
            photo_id: id.clone(),
            climb_uuid: climb.clone(),
            checked_on: input.checked_on,
            by,
            line_hash: line_hash(line),
            at: folder::now_rfc3339(),
        };
        st2.store.set_check(&check).map_err(ApiError::internal)?;
        Ok(Json(CheckOut::of(&check, line)))
    })
    .await
    .map_err(ApiError::internal)?
}

/// Takes the check off photo `id`'s line for `climb` (checked by mistake).
async fn delete_check(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath((id, climb)): UrlPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let had = tokio::task::spawn_blocking(move || st2.store.clear_check(&id, &climb))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    Ok(if had {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    })
}

/// How many earlier versions the desk's history panel lists.
pub const HISTORY_SHOWN: usize = 30;

/// One earlier version of a photo's lines, for the history panel.
#[derive(Serialize, Debug)]
struct EarlierOut {
    seq: i64,
    /// When this version was saved (its own `updated_at`).
    saved_at: String,
    /// When a newer save replaced it.
    replaced_at: String,
    lines: Vec<climbid_engine_topo::format::Line>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rock_mask: Option<Vec<climbid_engine_topo::format::Pt>>,
}

#[derive(Serialize, Debug)]
struct HistoryOut {
    /// Newest first. The current version isn't here: the desk already shows it.
    versions: Vec<EarlierOut>,
    /// Older versions exist beyond these.
    more: bool,
}

impl State {
    /// Photo `id`'s newest earlier versions. One that no longer reads (from a
    /// format before this one) is left out rather than failing the list.
    fn history_of(&self, id: &str) -> Result<HistoryOut> {
        let (rows, more) = self.store.recent_history(id, HISTORY_SHOWN)?;
        let versions = rows
            .into_iter()
            .filter_map(|e| {
                let s = Sidecar::from_json(&e.json).ok()?;
                Some(EarlierOut {
                    seq: e.seq,
                    saved_at: s.updated_at,
                    replaced_at: e.replaced_at,
                    lines: s.lines,
                    rock_mask: s.rock_mask,
                })
            })
            .collect();
        Ok(HistoryOut { versions, more })
    }
}

/// Earlier versions of a photo's lines. Restoring one is an ordinary save from
/// the page, so it is checked, kept in history and spread like any other.
async fn photo_history(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || st2.history_of(&id))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    let mut r = Json(out).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// A climb with lines on photos in the editor's crags.
#[derive(Serialize, Debug)]
struct LinedClimb {
    uuid: String,
    name: String,
    /// Photos with a line for it.
    photos: usize,
}

/// Climbs drawn on photos in the editor's crags whose name contains `q`.
async fn find_lines(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<LinedClimb>>, ApiError> {
    let crags = crags(scope);
    let needle = q.q.trim().to_lowercase();
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let ids: Vec<String> = st2
            .folder()
            .photos
            .values()
            .filter(|e| st2.check_area(e, &crags).is_ok())
            .map(|e| e.id.clone())
            .collect();
        let mut found: BTreeMap<String, LinedClimb> = BTreeMap::new();
        for id in ids {
            let Some(s) = st2.read_sidecar(&id).ok().flatten() else {
                continue;
            };
            for l in s.lines.iter().filter(|l| l.points.len() >= 2) {
                let name = st2
                    .pack
                    .as_ref()
                    .and_then(|p| p.climbs.get(&l.climb_uuid))
                    .map_or_else(|| l.climb_name.clone(), |c| c.name.clone());
                if !name.to_lowercase().contains(&needle) {
                    continue;
                }
                found
                    .entry(l.climb_uuid.clone())
                    .or_insert_with(|| LinedClimb {
                        uuid: l.climb_uuid.clone(),
                        name,
                        photos: 0,
                    })
                    .photos += 1;
            }
        }
        let mut out: Vec<LinedClimb> = found.into_values().collect();
        out.sort_by(|a, b| (a.name.to_lowercase(), &a.uuid).cmp(&(b.name.to_lowercase(), &b.uuid)));
        out.truncate(50);
        Json(out)
    })
    .await
    .map_err(ApiError::internal)
}

#[derive(Serialize)]
struct ClimbLines {
    climb_uuid: String,
    photos: Vec<LineOrigin>,
}

/// Every photo with a line for this climb, and how each stands against the
/// climb's newest line.
async fn climb_lines(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(climb): UrlPath<String>,
) -> Result<Json<ClimbLines>, ApiError> {
    let crags = crags(scope);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        Json(ClimbLines {
            photos: st2.climb_origins(&climb, &crags),
            climb_uuid: climb,
        })
    })
    .await
    .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_list_is_newest_first() {
        let photo = |id: &str, at: Option<&str>| PhotoEntry {
            id: id.into(),
            path: Default::default(),
            rel: format!("{id}.jpg"),
            captured_at: at.map(str::to_string),
            area: None,
            tagged_climbs: vec![],
            capture: None,
        };
        let sorted = newest_first(vec![
            // An older field export photo whose id sorts before the captures.
            photo("14bc4302_1796228894921", Some("2026-11-30T16:19:23.614Z")),
            photo("no_time", None),
            photo("web_1796760000000_aaaaaaaa", Some("2026-12-08T18:00:00Z")),
            photo("bad_time", Some("yesterday")),
            // Earlier in the same second as the next, by its fraction.
            photo("PXL_a", Some("2026-12-02T16:19:23.100Z")),
            photo("PXL_b", Some("2026-12-02T16:19:23.900Z")),
            // Written with an offset: 17:30 UTC, between the two captures.
            photo("offset", Some("2026-12-08T11:30:00-06:00")),
            photo("web_1796763600000_bbbbbbbb", Some("2026-12-08T19:00:00Z")),
        ]);
        let ids: Vec<&str> = sorted.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "web_1796763600000_bbbbbbbb",
                "web_1796760000000_aaaaaaaa",
                "offset",
                "PXL_b",
                "PXL_a",
                "14bc4302_1796228894921",
                "bad_time",
                "no_time",
            ]
        );
    }
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_topo::pack::testing as pk;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        app: Router,
        state: Arc<State>,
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
        let annotations = dir.path().join("annotations.db");
        let state = Arc::new(setup(
            State::load(&photos, &annotations, Some(&pack)).unwrap(),
        ));
        Fixture {
            app: app(state.clone()),
            state,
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
        let written = testdb::text(&f.annotations, "flat_1");
        assert!(written.contains("Big Flat Iron"));

        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(
            (list[0]["status"].as_str(), list[0]["lines"].as_u64()),
            (Some("ok"), Some(1))
        );
    }

    #[tokio::test]
    async fn swapped_names_save_with_a_warning_that_load_repeats() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sidecar = a["sidecar"].clone();
        // OpenBeta: The Flatiron (1) is left of Big Flat Iron (2). Drawn the other way round.
        sidecar["lines"] = serde_json::json!([
            {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.2, 0.9], [0.25, 0.3]]},
            {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron", "points": [[0.6, 0.9], [0.65, 0.3]]}
        ]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sidecar.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "a warning, not a refusal: {out}");
        assert_eq!(out["saved"], true);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "{out}");
        assert_eq!(issues[0]["level"], "warning");
        assert_eq!(issues[0]["at"], "lines[1].points[0]");
        assert!(
            issues[0]["message"]
                .as_str()
                .unwrap()
                .starts_with("\"The Flatiron\" and \"Big Flat Iron\" look swapped: ")
        );
        assert!(testdb::text(&f.annotations, "flat_1").contains("The Flatiron"));
        let (_, again) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        assert_eq!(again["issues"], out["issues"]);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["status"], "warnings");

        // Put right, the warning goes.
        let mut fixed = out["sidecar"].clone();
        fixed["lines"][0]["points"] = serde_json::json!([[0.7, 0.9], [0.75, 0.3]]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(fixed.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["issues"], serde_json::json!([]));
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
        assert!(!testdb::has(&f.annotations, "flat_1"));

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

    #[tokio::test]
    async fn the_photo_list_keeps_statuses_and_refreshes_them_on_change() {
        let f = fixture();
        let row = |v: &serde_json::Value| {
            let r = v
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == "flat_1")
                .cloned();
            r.map(|r| {
                (
                    r["status"].as_str().unwrap().to_string(),
                    r["lines"].as_u64().unwrap(),
                )
            })
        };
        let (s, v) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(row(&v), Some(("none".into(), 0)));
        assert_eq!(
            f.state.cached_statuses(),
            1,
            "listing caches each photo's status"
        );

        // A save shows on the next listing.
        let (s, _) = save_one_line(&f, "Fresh Line").await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = call(&f.app, "GET", "/api/photos", None).await;
        let saved = row(&v).unwrap();
        assert_ne!(saved.0, "none");
        assert_eq!(saved.1, 1);

        // A save that is refused changes nothing.
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut bad = a["sidecar"].clone();
        bad["lines"] =
            serde_json::json!([{"climb_uuid": "", "climb_name": "", "points": [[2.0, 2.0]]}]);
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(bad.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, v) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(row(&v), Some(saved.clone()));

        // Deleted: off the list and out of the cache. Restored: listed as it was.
        let (s, _) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(f.state.cached_statuses(), 0);
        let (_, v) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(row(&v), None);
        let (s, _) = call(&f.app, "POST", "/api/trash/flat_1/restore", None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(row(&v), Some(saved));
    }

    fn history(f: &Fixture) -> Vec<String> {
        testdb::history(&f.annotations, "flat_1")
    }

    fn line(climb: &str, name: &str, x: f64) -> climbid_engine_topo::format::Line {
        serde_json::from_value(serde_json::json!({
            "climb_uuid": climb, "climb_name": name, "points": [[x, 0.9], [x, 0.3]]
        }))
        .unwrap()
    }

    fn saved_lines(f: &Fixture) -> Vec<(String, String)> {
        f.state
            .sidecar("flat_1")
            .map(|s| {
                s.lines
                    .into_iter()
                    .map(|l| (l.climb_uuid, l.climb_name))
                    .collect()
            })
            .unwrap_or_default()
    }

    type Updated = Result<Option<Result<Vec<Issue>, Vec<Issue>>>, String>;

    /// Starts an `update_lines` on flat_1 that adds `add` to the lines it read,
    /// and holds it after the read until the returned sender is used.
    fn held_update(
        f: &Fixture,
        add: climbid_engine_topo::format::Line,
    ) -> (
        std::sync::mpsc::Sender<()>,
        std::thread::JoinHandle<Updated>,
    ) {
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let st = f.state.clone();
        let t = std::thread::spawn(move || {
            st.update_lines("flat_1", |current| {
                let mut lines = current.map(|s| s.lines.clone()).unwrap_or_default();
                read_tx.send(()).unwrap();
                go_rx.recv().unwrap();
                lines.push(add);
                Some(lines)
            })
        });
        read_rx.recv().unwrap();
        (go_tx, t)
    }

    #[tokio::test]
    async fn two_line_updates_at_once_both_land() {
        let f = fixture();
        let (go, first) = held_update(&f, line(pk::BIG_FLAT_IRON, "Big Flat Iron", 0.4));
        // A second update starts while the first has read but not saved.
        let st = f.state.clone();
        let second = std::thread::spawn(move || {
            st.update_lines("flat_1", |current| {
                let mut lines = current.map(|s| s.lines.clone()).unwrap_or_default();
                lines.push(line(pk::THE_FLATIRON, "The Flatiron", 0.6));
                Some(lines)
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!second.is_finished(), "the second waits for the first");
        go.send(()).unwrap();
        first.join().unwrap().unwrap().unwrap().unwrap();
        second.join().unwrap().unwrap().unwrap().unwrap();
        assert_eq!(
            saved_lines(&f),
            vec![
                (pk::BIG_FLAT_IRON.to_string(), "Big Flat Iron".to_string()),
                (pk::THE_FLATIRON.to_string(), "The Flatiron".to_string()),
            ],
            "neither update saved over the other"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_desk_save_during_a_line_update_is_not_saved_over() {
        let f = fixture();
        let (go, update) = held_update(&f, line(pk::THE_FLATIRON, "The Flatiron", 0.6));
        // Someone saves Big Flat Iron on the desk while the update is held.
        let app = f.app.clone();
        let (_, a) = call(&app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sidecar = a["sidecar"].clone();
        sidecar["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
            "points": [[0.4, 0.9], [0.45, 0.3]]
        }]);
        let save = tokio::spawn(async move {
            call(
                &app,
                "PUT",
                "/api/photos/flat_1/annotation",
                Some(sidecar.to_string()),
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!save.is_finished(), "the desk save waits for the update");
        go.send(()).unwrap();
        update.join().unwrap().unwrap().unwrap().unwrap();
        let (s, body) = save.await.unwrap();
        assert_eq!(s, StatusCode::OK, "{body}");
        // The desk save came last, so its lines are the ones saved: the update
        // didn't write lines it read before the desk save over it.
        assert_eq!(
            saved_lines(&f),
            vec![(pk::BIG_FLAT_IRON.to_string(), "Big Flat Iron".to_string())]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_photo_deleted_during_a_line_update_stays_deleted() {
        let f = fixture();
        save_one_line(&f, "Big Flat Iron").await;
        let (go, update) = held_update(&f, line(pk::THE_FLATIRON, "The Flatiron", 0.6));
        let (s, body) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        go.send(()).unwrap();
        assert!(update.join().unwrap().is_err(), "the update is refused");
        // No sidecar came back, and the trash still has the one it took.
        assert!(!testdb::has(&f.annotations, "flat_1"));
        assert!(f.state.is_deleted("flat_1"));
        let (_, trash) = call(&f.app, "GET", "/api/trash", None).await;
        assert_eq!(trash[0]["lines"], 1, "{trash}");
    }

    #[tokio::test]
    async fn a_line_update_that_changes_nothing_writes_nothing() {
        let f = fixture_with(State::with_history);
        save_one_line(&f, "Big Flat Iron").await;
        let before = testdb::text(&f.annotations, "flat_1");
        let mut seen = None;
        let out = f.state.update_lines("flat_1", |current| {
            seen = current.map(|s| s.lines.len());
            None
        });
        assert_eq!(out, Ok(None));
        assert_eq!(seen, Some(1), "it was shown the saved lines");
        assert_eq!(testdb::text(&f.annotations, "flat_1"), before);
        assert!(history(&f).is_empty());
    }

    #[tokio::test]
    async fn without_a_sidecar_a_line_update_starts_from_the_photos_template() {
        let f = fixture();
        let out = f.state.update_lines("flat_1", |current| {
            assert!(current.is_none());
            Some(vec![line(pk::BIG_FLAT_IRON, "Big Flat Iron", 0.4)])
        });
        assert!(matches!(out, Ok(Some(Ok(_)))), "{out:?}");
        let s = f.state.sidecar("flat_1").unwrap();
        assert_eq!(s.lines.len(), 1);
        assert_eq!(s.photo.area_uuid.as_deref(), Some(pk::FLATIRON));
        // An unknown photo gets nothing written.
        assert!(f.state.update_lines("nope", |_| Some(vec![])).is_err());
        assert!(!testdb::has(&f.annotations, "nope"));
    }

    #[tokio::test]
    async fn without_history_nothing_extra_is_written() {
        let f = fixture();
        save_one_line(&f, "Big Flat Iron").await;
        save_one_line(&f, "Big Flat Iron").await;
        assert!(history(&f).is_empty());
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
        assert!(h[0].contains("First Name"), "oldest first");
        assert!(h[1].contains("Second Name"));
        let now = testdb::text(&f.annotations, "flat_1");
        assert!(now.contains("Third Name"));
        // History files are not sidecars the photo list or checker should see.
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list.as_array().unwrap().len(), 1);
    }

    /// A save with these precondition headers; the status, the body and the
    /// response's ETag.
    async fn put_with(
        f: &Fixture,
        sidecar: &serde_json::Value,
        headers: &[(&str, &str)],
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder()
            .method("PUT")
            .uri("/api/photos/flat_1/annotation");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Body::from(sidecar.to_string())).unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The method recorded for photo `flat_1`'s line for `climb`.
    fn method_on_flat(f: &Fixture, climb: &str) -> Option<String> {
        f.state
            .store
            .origins_of_photo("flat_1")
            .unwrap()
            .into_iter()
            .find(|o| o.climb_uuid == climb)
            .and_then(|o| o.method)
    }

    fn two_lines(sidecar: &serde_json::Value, x: f64) -> serde_json::Value {
        let mut s = sidecar.clone();
        s["lines"] = serde_json::json!([
            {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron",
             "points": [[x, 0.9], [x + 0.05, 0.3]]},
            {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron",
             "points": [[x + 0.2, 0.9], [x + 0.25, 0.3]]}
        ]);
        s
    }

    #[tokio::test]
    async fn a_desk_save_records_how_each_changed_line_was_made() {
        let f = fixture();
        let (a, _) = get_annotation_with_etag(&f).await;
        let sc = a["sidecar"].clone();
        // No header: drawn by hand.
        let (s, out) = put_with(&f, &two_lines(&sc, 0.1), &[]).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
            Some("hand")
        );
        assert_eq!(
            method_on_flat(&f, pk::THE_FLATIRON).as_deref(),
            Some("hand")
        );

        // The page says one was snapped and names a third climb that isn't
        // drawn: only the line that moved takes the claim.
        let (a, v) = get_annotation_with_etag(&f).await;
        let mut moved = a["sidecar"].clone();
        moved["lines"][0]["points"] = serde_json::json!([[0.3, 0.9], [0.32, 0.3]]);
        let header = serde_json::json!({
            pk::BIG_FLAT_IRON: "snapped",
            pk::THE_FLATIRON: "named_by_order",
            "local:not-drawn": "manual_aligned",
        })
        .to_string();
        let tag = v.unwrap();
        let (s, out) = put_with(
            &f,
            &moved,
            &[(LINE_METHODS_HEADER, &header), ("if-match", &tag)],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
            Some("snapped")
        );
        assert_eq!(
            method_on_flat(&f, pk::THE_FLATIRON).as_deref(),
            Some("hand"),
            "unchanged, so its record stays as it was"
        );
        assert!(
            f.state
                .store
                .origins_of_photo("flat_1")
                .unwrap()
                .iter()
                .all(|o| o.climb_uuid != "local:not-drawn")
        );

        // The origins API shows it.
        let (s, list) = call(&f.app, "GET", "/api/photos/flat_1/origins", None).await;
        assert_eq!(s, StatusCode::OK);
        let big = list
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["climb_uuid"] == pk::BIG_FLAT_IRON)
            .unwrap();
        assert_eq!(big["method"], "snapped");
        assert_eq!(big["kind"], "drawn");
    }

    #[tokio::test]
    async fn a_desk_save_with_a_bad_line_methods_header_is_refused_and_saves_nothing() {
        let f = fixture();
        let (a, _) = get_annotation_with_etag(&f).await;
        let sc = with_line(&a["sidecar"], "Big Flat Iron", 0.1);
        let many: serde_json::Map<String, serde_json::Value> = (0..=MAX_LINE_METHODS)
            .map(|i| (format!("local:c{i}"), serde_json::json!("hand")))
            .collect();
        let many = serde_json::Value::Object(many).to_string();
        let cases = [
            ("not json", "snapped".to_string()),
            ("a list", r#"["snapped"]"#.to_string()),
            ("not a string", format!(r#"{{"{}": 3}}"#, pk::BIG_FLAT_IRON)),
            (
                "unknown",
                format!(r#"{{"{}": "magic"}}"#, pk::BIG_FLAT_IRON),
            ),
            (
                "carried is the server's",
                format!(r#"{{"{}": "carried"}}"#, pk::BIG_FLAT_IRON),
            ),
            (
                "guess is the server's",
                format!(r#"{{"{}": "guess"}}"#, pk::BIG_FLAT_IRON),
            ),
            ("empty climb", r#"{"": "hand"}"#.to_string()),
            ("too many", many),
        ];
        for (what, header) in cases {
            let (s, out) = put_with(&f, &sc, &[(LINE_METHODS_HEADER, &header)]).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {out}");
            assert!(
                out["error"].as_str().unwrap().contains(LINE_METHODS_HEADER),
                "{what}: {out}"
            );
            assert!(!testdb::has(&f.annotations, "flat_1"), "{what}");
            assert!(f.state.store.origins_of_photo("flat_1").unwrap().is_empty());
        }
        // An empty header is the same as none.
        let (s, out) = put_with(&f, &sc, &[(LINE_METHODS_HEADER, " ")]).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
            Some("hand")
        );
    }

    #[test]
    fn line_methods_reads_only_what_a_person_can_claim() {
        let m = line_methods(
            r#"{"a": "hand", "b": "snapped", "c": "named_by_order", "d": "manual_aligned", "e": "traced"}"#,
        )
        .unwrap();
        assert_eq!(m.len(), 5);
        assert_eq!(method_of(&m, "e"), "traced");
        assert_eq!(method_of(&m, "b"), "snapped");
        assert_eq!(method_of(&m, "zzz"), "hand");
        assert!(line_methods("").unwrap().is_empty());
        assert!(line_methods("{}").unwrap().is_empty());
        for bad in [
            "[]",
            "null",
            r#"{"a": "carried"}"#,
            r#"{"a": "guess"}"#,
            r#"{"a": "HAND"}"#,
            r#"{"a": null}"#,
        ] {
            assert!(line_methods(bad).is_err(), "{bad}");
        }
        let long = format!(r#"{{"{}": "hand"}}"#, "x".repeat(201));
        assert!(line_methods(&long).is_err());
    }

    fn with_line(sidecar: &serde_json::Value, name: &str, x: f64) -> serde_json::Value {
        let mut s = sidecar.clone();
        s["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": name,
            "points": [[x, 0.9], [x + 0.05, 0.3]]
        }]);
        s
    }

    async fn get_annotation_with_etag(f: &Fixture) -> (serde_json::Value, Option<String>) {
        let res = f
            .app
            .clone()
            .oneshot(
                Request::get("/api/photos/flat_1/annotation")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let etag = res
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (serde_json::from_slice(&bytes).unwrap(), etag)
    }

    #[tokio::test]
    async fn a_save_from_an_old_copy_of_the_lines_is_refused_and_writes_nothing() {
        let f = fixture_with(State::with_history);
        // Nothing saved yet: no version, no ETag.
        let (a, etag) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], serde_json::Value::Null);
        assert_eq!(etag, None);
        let template = a["sidecar"].clone();

        // Two people open the unsaved photo. The first save wins...
        let (s, one) = put_with(
            &f,
            &with_line(&template, "Ann's", 0.3),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{one}");
        let v1 = one["version"].as_str().unwrap().to_string();
        assert_eq!(v1.len(), 16);
        // ...the second, also made from nothing, is refused.
        let (s, two) = put_with(
            &f,
            &with_line(&template, "Bo's", 0.6),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{two}");
        assert_eq!(two["saved"], false);
        assert_eq!(two["stale"], true);
        assert!(
            two["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Reload")
        );
        assert!(testdb::text(&f.annotations, "flat_1").contains("Ann's"));

        // Reading again gives the version just saved, in the body and as an ETag.
        let (a, etag) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], v1.as_str());
        assert_eq!(etag.as_deref(), Some(format!("\"{v1}\"").as_str()));

        // Bo reloads and saves from v1: fine, and the version moves on.
        let quoted = format!("\"{v1}\"");
        let (s, three) = put_with(
            &f,
            &with_line(&a["sidecar"], "Bo's", 0.6),
            &[("if-match", &quoted)],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{three}");
        let v2 = three["version"].as_str().unwrap().to_string();
        assert_ne!(v2, v1);
        // Ann, still on v1, is refused now, quoted or bare, weak or strong.
        for tag in [quoted.clone(), v1.clone(), format!("W/\"{v1}\"")] {
            let (s, body) = put_with(
                &f,
                &with_line(&a["sidecar"], "Ann again", 0.2),
                &[("if-match", &tag)],
            )
            .await;
            assert_eq!(s, StatusCode::CONFLICT, "{tag}: {body}");
        }
        // So is a save claiming there was nothing there.
        let (s, _) = put_with(
            &f,
            &with_line(&a["sidecar"], "Ann again", 0.2),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        // Nothing refused was written or kept as history.
        let now = testdb::text(&f.annotations, "flat_1");
        assert!(now.contains("Bo's") && !now.contains("Ann again"));
        assert_eq!(history(&f).len(), 1);
        let (a, _) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], v2.as_str());
    }

    #[tokio::test]
    async fn a_save_without_a_version_still_saves_as_before() {
        let f = fixture();
        // An older page, a script, or `If-Match: *`: last writer wins, as before.
        let (s, body) = save_one_line(&f, "Old Page").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (a, _) = get_annotation_with_etag(&f).await;
        let (s, body) = put_with(
            &f,
            &with_line(&a["sidecar"], "Star", 0.5),
            &[("if-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, _) = save_one_line(&f, "Old Page Again").await;
        assert_eq!(s, StatusCode::OK);
        assert!(testdb::text(&f.annotations, "flat_1").contains("Old Page Again"));
    }

    #[tokio::test]
    async fn a_stale_save_that_is_also_invalid_is_refused_as_stale() {
        let f = fixture();
        let (a, _) = get_annotation_with_etag(&f).await;
        let (s, _) = save_one_line(&f, "First").await;
        assert_eq!(s, StatusCode::OK);
        let mut bad = with_line(&a["sidecar"], "Off the photo", 0.3);
        bad["lines"][0]["points"][0][0] = serde_json::json!(1.7);
        let (s, body) = put_with(&f, &bad, &[("if-none-match", "*")]).await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        // A current but invalid one gets the checks' answer.
        let (a, _) = get_annotation_with_etag(&f).await;
        let v = format!("\"{}\"", a["version"].as_str().unwrap());
        let mut bad = with_line(&a["sidecar"], "Off the photo", 0.3);
        bad["lines"][0]["points"][0][0] = serde_json::json!(1.7);
        let (s, body) = put_with(&f, &bad, &[("if-match", &v)]).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body.get("stale"), None);
    }

    #[tokio::test]
    async fn a_redraw_between_opening_and_saving_makes_the_desk_save_stale() {
        let f = fixture_with(State::with_history);
        let (s, _) = save_one_line(&f, "Drawn").await;
        assert_eq!(s, StatusCode::OK);
        let (a, _) = get_annotation_with_etag(&f).await;
        let v = format!("\"{}\"", a["version"].as_str().unwrap());
        // Canonical lines redraw it from another photo meanwhile.
        f.state
            .update_lines("flat_1", |_| {
                Some(vec![line(pk::BIG_FLAT_IRON, "Redrawn", 0.7)])
            })
            .unwrap()
            .unwrap()
            .unwrap();
        let (s, _) = put_with(
            &f,
            &with_line(&a["sidecar"], "Desk", 0.2),
            &[("if-match", &v)],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert!(testdb::text(&f.annotations, "flat_1").contains("Redrawn"));
    }

    #[test]
    fn versions_are_short_stable_hashes_of_the_stored_text() {
        assert_eq!(version_of("abc"), version_of("abc"));
        assert_ne!(version_of("abc"), version_of("abd"));
        assert_eq!(version_of("abc").len(), 16);
        assert!(version_of("x").chars().all(|c| c.is_ascii_hexdigit()));
        let h = |pairs: &[(&str, &str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    HeaderValue::from_str(v).unwrap(),
                );
            }
            Base::from_headers(&m)
        };
        assert_eq!(h(&[]), Base::Any);
        assert_eq!(h(&[("if-match", "*")]), Base::Any);
        assert_eq!(h(&[("if-none-match", "*")]), Base::Nothing);
        assert_eq!(h(&[("if-none-match", "\"abc\"")]), Base::Any);
        assert_eq!(h(&[("if-match", "\"ab12\"")]), Base::Version("ab12".into()));
        assert_eq!(
            h(&[("if-match", "W/\"ab12\"")]),
            Base::Version("ab12".into())
        );
        assert_eq!(
            h(&[("if-match", "\"ab12\""), ("if-none-match", "*")]),
            Base::Version("ab12".into()),
            "If-Match wins"
        );
        assert!(Base::Any.allows(None) && Base::Any.allows(Some("x")));
        assert!(Base::Nothing.allows(None) && !Base::Nothing.allows(Some("x")));
        let v = Base::Version(version_of("x"));
        assert!(v.allows(Some("x")) && !v.allows(Some("y")) && !v.allows(None));
    }

    #[tokio::test]
    async fn earlier_versions_list_newest_first_with_their_lines() {
        let f = fixture_with(State::with_history);
        let (s, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h, serde_json::json!({"versions": [], "more": false}));
        let (s, _) = call(&f.app, "GET", "/api/photos/nope/history", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        for name in ["One", "Two", "Three"] {
            let (s, _) = save_one_line(&f, name).await;
            assert_eq!(s, StatusCode::OK);
        }
        let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        assert_eq!(h["more"], false);
        let v = h["versions"].as_array().unwrap();
        // The current version (Three) isn't listed; the rest are, newest first.
        let names: Vec<&str> = v
            .iter()
            .map(|x| x["lines"][0]["climb_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Two", "One"]);
        assert!(v[0]["seq"].as_i64() > v[1]["seq"].as_i64());
        for x in v {
            assert!(x["saved_at"].as_str().unwrap().ends_with('Z'), "{x}");
            assert!(x["replaced_at"].as_str().unwrap().ends_with('Z'), "{x}");
            assert_eq!(x["lines"][0]["points"][0], serde_json::json!([0.4, 0.9]));
            assert!(x.get("rock_mask").is_none());
        }
    }

    #[tokio::test]
    async fn history_lists_at_most_a_page_skips_unreadable_versions_and_says_there_is_more() {
        let f = fixture_with(State::with_history);
        let (s, _) = save_one_line(&f, "First").await;
        assert_eq!(s, StatusCode::OK);
        // A version from an older format that no longer reads.
        let store = f.state.store().clone();
        let good = testdb::text(&f.annotations, "flat_1");
        store
            .put_sidecar("flat_1", "{\"not\": \"a sidecar\"}", true)
            .unwrap();
        store.put_sidecar("flat_1", &good, true).unwrap();
        for n in 0..HISTORY_SHOWN + 2 {
            let (s, _) = save_one_line(&f, &format!("Save {n}")).await;
            assert_eq!(s, StatusCode::OK);
        }
        let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        assert_eq!(h["more"], true);
        let v = h["versions"].as_array().unwrap();
        assert_eq!(v.len(), HISTORY_SHOWN);
        assert_eq!(
            v[0]["lines"][0]["climb_name"],
            format!("Save {}", HISTORY_SHOWN)
        );
        assert!(v.iter().all(|x| x["lines"][0]["climb_name"] != "First"));

        // Fewer versions: the unreadable one is left out, the rest still list.
        let f = fixture_with(State::with_history);
        save_one_line(&f, "First").await;
        let good = testdb::text(&f.annotations, "flat_1");
        let store = f.state.store().clone();
        store
            .put_sidecar("flat_1", "{\"not\": \"a sidecar\"}", true)
            .unwrap();
        store.put_sidecar("flat_1", &good, true).unwrap();
        let (s, _) = save_one_line(&f, "Last").await;
        assert_eq!(s, StatusCode::OK);
        let (s, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        assert_eq!(s, StatusCode::OK);
        let names: Vec<&str> = h["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["lines"][0]["climb_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["First", "First"], "the version before and after it");
    }

    #[tokio::test]
    async fn restoring_an_earlier_version_is_a_save_that_keeps_the_current_one() {
        let f = fixture_with(State::with_history);
        save_one_line(&f, "Good Line").await;
        save_one_line(&f, "Bad Redraw").await;
        let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        let good = h["versions"][0].clone();
        assert_eq!(good["lines"][0]["climb_name"], "Good Line");
        // The page puts the old lines back and saves from the current version.
        let (a, _) = get_annotation_with_etag(&f).await;
        let mut sidecar = a["sidecar"].clone();
        sidecar["lines"] = good["lines"].clone();
        let v = format!("\"{}\"", a["version"].as_str().unwrap());
        let (s, body) = put_with(&f, &sidecar, &[("if-match", &v)]).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(testdb::text(&f.annotations, "flat_1").contains("Good Line"));
        // The bad one is now history too, so the restore can be undone the same way.
        let (_, h) = call(&f.app, "GET", "/api/photos/flat_1/history", None).await;
        assert_eq!(h["versions"][0]["lines"][0]["climb_name"], "Bad Redraw");
        assert_eq!(h["versions"][1]["lines"][0]["climb_name"], "Good Line");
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
        assert!(
            !!testdb::db(&f.annotations).names().unwrap().is_empty(),
            "nothing written"
        );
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
        assert!(testdb::db(&f.annotations).names().unwrap().is_empty());
    }

    fn note_body(n: &str) -> Option<String> {
        Some(serde_json::json!({ "note": n }).to_string())
    }

    /// A raw request (a voice clip), answering status, content type and body.
    async fn send_bytes(
        app: &Router,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Option<String>, Vec<u8>) {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(t) = content_type {
            b = b.header(header::CONTENT_TYPE, t);
        }
        let res = app
            .clone()
            .oneshot(b.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        (status, ct, bytes)
    }

    /// The first bytes of a WebM file (EBML header), then some "audio".
    fn webm(n: usize) -> Vec<u8> {
        let mut v = vec![0x1A, 0x45, 0xDF, 0xA3];
        v.resize(n.max(4), 7);
        v
    }

    #[tokio::test]
    async fn notes_are_tidied_checked_kept_and_cleared() {
        let f = fixture();
        let long = "x".repeat(MAX_NOTE_CHARS + 1);
        for body in [
            note_body(&long),
            note_body("bad\u{7}bell"),
            Some("{not json".into()),
            Some(r#"{"note": 7}"#.into()),
        ] {
            let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/note", body.clone()).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
        }
        assert!(
            testdb::db(&f.annotations).notes().unwrap().is_empty(),
            "nothing written"
        );
        let (s, _) = call(&f.app, "PUT", "/api/photos/nope/note", note_body("A")).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let exact = "é".repeat(MAX_NOTE_CHARS);
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/note", note_body(&exact)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        // Spaces tidied within each line; line breaks kept; ends trimmed.
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/note",
            note_body("  big  roof,\tleft of\r\nthe gully \n\n"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "note": "big roof, left of\nthe gully", "voice": null })
        );
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["note"], "big roof, left of\nthe gully");
        assert_eq!(list[0]["voice"], serde_json::Value::Null);
        // Kept in the database: a restarted desk still shows it.
        let again = State::load(&f.state.folder().root.clone(), &f.annotations, None).unwrap();
        assert_eq!(
            again.note("flat_1").text.as_deref(),
            Some("big roof, left of\nthe gully")
        );
        // Blank, or no note at all, clears it.
        for body in [note_body("  \n "), Some("{}".into())] {
            let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/note", body).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(out["note"], serde_json::Value::Null);
        }
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["note"], serde_json::Value::Null);
        assert!(testdb::db(&f.annotations).notes().unwrap().is_empty());
    }

    #[tokio::test]
    async fn voice_clips_are_kept_played_replaced_and_removed() {
        let f = fixture();
        let uri = "/api/photos/flat_1/voice";
        let (s, _, _) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "no clip yet");

        // Refused: not audio, the header says not audio, too long, too big, no such photo.
        let refused = [
            (
                uri.to_string(),
                Some("audio/webm"),
                b"<html>not audio</html>".to_vec(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                uri.to_string(),
                Some("text/html"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                format!("{uri}?ms={}", MAX_VOICE_MS + 1),
                Some("audio/webm"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                format!("{uri}?ms=-1"),
                Some("audio/webm"),
                webm(100),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                uri.to_string(),
                Some("audio/webm"),
                webm(MAX_VOICE_BYTES + 1),
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                "/api/photos/nope/voice".to_string(),
                Some("audio/webm"),
                webm(100),
                StatusCode::NOT_FOUND,
            ),
        ];
        for (u, t, body, want) in refused {
            let (s, _, out) = send_bytes(&f.app, "PUT", &u, t, body).await;
            assert_eq!(s, want, "{u} {t:?} {}", String::from_utf8_lossy(&out));
        }
        assert!(
            testdb::db(&f.annotations).notes().unwrap().is_empty(),
            "nothing written"
        );

        // Chrome's recording: WebM with codecs in the type.
        let clip = webm(2000);
        let (s, _, out) = send_bytes(
            &f.app,
            "PUT",
            &format!("{uri}?ms=4200"),
            Some("audio/webm;codecs=opus"),
            clip.clone(),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&out));
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["voice"]["mime"], "audio/webm");
        assert_eq!(out["voice"]["duration_ms"], 4200);
        assert_eq!(out["voice"]["bytes"], 2000);
        let (s, ct, body) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!((s, ct.as_deref()), (StatusCode::OK, Some("audio/webm")));
        assert_eq!(body, clip);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["voice"]["duration_ms"], 4200);

        // A typed note beside it; then Safari's MP4 replaces the clip, the note stays.
        call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/note",
            note_body("the arete"),
        )
        .await;
        let mut mp4 = vec![0, 0, 0, 0x18];
        mp4.extend_from_slice(b"ftypM4A ");
        mp4.resize(300, 1);
        let (s, _, out) = send_bytes(
            &f.app,
            "PUT",
            &format!("{uri}?ms=900"),
            Some("audio/mp4"),
            mp4.clone(),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["note"], "the arete");
        assert_eq!(out["voice"]["mime"], "audio/mp4");
        let (_, ct, body) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!((ct.as_deref(), body), (Some("audio/mp4"), mp4));
        // Ogg from Firefox; the bytes decide its type, not the header.
        let mut ogg = b"OggS".to_vec();
        ogg.resize(50, 0);
        let (s, _, out) = send_bytes(&f.app, "PUT", uri, Some("video/webm"), ogg).await;
        assert_eq!(s, StatusCode::OK);
        let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(out["voice"]["mime"], "audio/ogg");
        assert_eq!(out["voice"]["duration_ms"], 0, "no length sent");

        // Removing the clip keeps the typed note.
        let (s, out) = call(&f.app, "DELETE", uri, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            out,
            serde_json::json!({ "id": "flat_1", "note": "the arete", "voice": null })
        );
        let (s, _, _) = send_bytes(&f.app, "GET", uri, None, vec![]).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["voice"], serde_json::Value::Null);
        assert_eq!(list[0]["note"], "the arete");
        // A clip alone, then removed, leaves nothing behind.
        call(&f.app, "PUT", "/api/photos/flat_1/note", note_body("")).await;
        send_bytes(&f.app, "PUT", uri, Some("audio/webm"), webm(10)).await;
        call(&f.app, "DELETE", uri, None).await;
        assert!(testdb::db(&f.annotations).notes().unwrap().is_empty());
        assert!(f.state.notes.read().unwrap().is_empty());
    }

    fn starts_body(starts: &[(&str, &str, [f64; 2])]) -> Option<String> {
        let starts: Vec<_> = starts
            .iter()
            .map(|(u, n, at)| serde_json::json!({"climb_uuid": u, "climb_name": n, "at": at}))
            .collect();
        Some(serde_json::json!({ "starts": starts }).to_string())
    }

    #[tokio::test]
    async fn capture_starts_become_start_only_lines_and_a_retry_changes_nothing() {
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let s2 = saved.clone();
        let f = fixture_with(move |s| {
            s.with_on_save(Arc::new(move |id, _, _| s2.lock().unwrap().push(id)))
        });
        let edited = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let e2 = edited.clone();
        f.state
            .set_on_edit(Arc::new(move |_, climbs| e2.lock().unwrap().push(climbs)));
        let body = starts_body(&[
            (pk::BIG_FLAT_IRON, "Big Flat Iron", [0.3, 0.9]),
            (pk::THE_FLATIRON, "  The   Flatiron ", [0.2, 0.85]),
        ]);
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body.clone()).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["saved"], true);
        assert_eq!(
            out["placed"],
            serde_json::json!([pk::BIG_FLAT_IRON, pk::THE_FLATIRON])
        );
        assert_eq!(out["kept"], serde_json::json!([]));

        // On the photo's template: upright size, its area, one point per climb.
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        assert_eq!(a["saved"], true);
        assert_eq!(a["issues"], serde_json::json!([]));
        let sc = &a["sidecar"];
        assert_eq!(
            (
                sc["photo"]["width"].as_u64(),
                sc["photo"]["height"].as_u64()
            ),
            (Some(30), Some(40))
        );
        assert_eq!(sc["photo"]["area_uuid"], pk::FLATIRON);
        assert_eq!(sc["lines"][0]["points"], serde_json::json!([[0.3, 0.9]]));
        assert_eq!(sc["lines"][1]["climb_name"], "The Flatiron", "name tidied");
        assert_eq!(sc["lines"][1]["points"], serde_json::json!([[0.2, 0.85]]));
        assert_eq!(sc["lines"][1]["start"], "ground");

        // The desk list counts them as starts, not lines.
        let (_, list) = call(&f.app, "GET", "/api/photos", None).await;
        assert_eq!(
            (
                list[0]["status"].as_str(),
                list[0]["lines"].as_u64(),
                list[0]["starts"].as_u64()
            ),
            (Some("ok"), Some(0), Some(2))
        );

        // The live index hears about the save, but nothing spreads and no
        // line origin is recorded: a start isn't a line yet.
        assert_eq!(*saved.lock().unwrap(), ["flat_1"]);
        assert!(edited.lock().unwrap().is_empty());
        assert!(f.state.photo_origins("flat_1").is_empty());

        // The same starts again (an upload retried): nothing written.
        let text = testdb::text(&f.annotations, "flat_1");
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(out["saved"], false);
        assert_eq!(out["placed"].as_array().unwrap().len(), 2);
        assert_eq!(testdb::text(&f.annotations, "flat_1"), text);
        assert_eq!(saved.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_start_moves_a_start_but_never_a_drawn_line() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        let drawn = serde_json::json!([[0.4, 0.9], [0.45, 0.3]]);
        sc["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": drawn
        }]);
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/starts",
            starts_body(&[
                (pk::BIG_FLAT_IRON, "Big Flat Iron", [0.1, 0.1]),
                (pk::THE_FLATIRON, "The Flatiron", [0.2, 0.85]),
            ]),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["placed"], serde_json::json!([pk::THE_FLATIRON]));
        assert_eq!(out["kept"], serde_json::json!([pk::BIG_FLAT_IRON]));
        let sc = f.state.sidecar("flat_1").unwrap();
        assert_eq!(
            serde_json::json!(sc.lines[0].points),
            drawn,
            "drawn line untouched"
        );
        assert_eq!(sc.lines[1].points, vec![[0.2, 0.85]]);

        // Tapped again somewhere else: the start moves, nothing else does.
        let (_, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/starts",
            starts_body(&[(pk::THE_FLATIRON, "The Flatiron", [0.6, 0.8])]),
        )
        .await;
        assert_eq!(out["saved"], true);
        let sc = f.state.sidecar("flat_1").unwrap();
        assert_eq!(sc.lines.len(), 2);
        assert_eq!(serde_json::json!(sc.lines[0].points), drawn);
        assert_eq!(sc.lines[1].points, vec![[0.6, 0.8]]);

        // None sent: nothing to do.
        let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", starts_body(&[])).await;
        assert_eq!((s, out["saved"].as_bool()), (StatusCode::OK, Some(false)));
    }

    #[tokio::test]
    async fn bad_starts_are_refused_and_nothing_is_written() {
        let f = fixture();
        let too_many: Vec<(String, [f64; 2])> = (0..=MAX_STARTS)
            .map(|i| (format!("local:climb-{i}"), [0.5, 0.5]))
            .collect();
        let too_many: Vec<(&str, &str, [f64; 2])> = too_many
            .iter()
            .map(|(u, at)| (u.as_str(), "X", *at))
            .collect();
        let long = "x".repeat(MAX_START_NAME + 1);
        for (body, why) in [
            (Some("{not json".to_string()), "not JSON"),
            (Some(r#"{"starts": [{"climb_uuid": "local:a", "climb_name": "A", "at": [0.5]}]}"#.into()), "one coordinate"),
            (Some(r#"{"starts": [], "extra": 1}"#.into()), "unknown field"),
            (Some(r#"{"starts": [{"climb_uuid": "local:a", "climb_name": "A", "at": [0.5, 0.5], "end": "top"}]}"#.into()), "unknown start field"),
            (starts_body(&too_many), "too many"),
            (starts_body(&[("local:a", "A", [0.1, 0.1]), ("local:a", "A", [0.2, 0.2])]), "two starts for a climb"),
            (starts_body(&[("local:a", "   ", [0.1, 0.1])]), "no name"),
            (starts_body(&[("local:a", &long, [0.1, 0.1])]), "long name"),
        ] {
            let (s, _) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{why}");
        }
        // Checked like any line: off the photo, a malformed climb id, a climb
        // the pack doesn't have.
        for (body, at) in [
            (
                starts_body(&[(pk::BIG_FLAT_IRON, "Big Flat Iron", [1.2, 0.5])]),
                "lines[0].points[0]",
            ),
            (
                starts_body(&[("Not A Uuid", "X", [0.5, 0.5])]),
                "lines[0].climb_uuid",
            ),
            (
                starts_body(&[("11111111-2222-4333-8444-555555555555", "Gone", [0.5, 0.5])]),
                "lines[0].climb_uuid",
            ),
        ] {
            let (s, out) = call(&f.app, "PUT", "/api/photos/flat_1/starts", body).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
            assert_eq!(out["saved"], false);
            assert_eq!(out["issues"][0]["at"], at, "{out}");
            assert_eq!(out["placed"], serde_json::json!([]));
        }
        assert!(!testdb::has(&f.annotations, "flat_1"), "nothing written");
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/nope/starts",
            starts_body(&[(pk::BIG_FLAT_IRON, "Big Flat Iron", [0.5, 0.5])]),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_crag_admin_puts_starts_only_on_photos_in_their_crags() {
        let c = crag();
        let admin = as_crag_admin(&c, &[pk::PEDESTAL]);
        let (s, out) = call(
            &admin,
            "PUT",
            "/api/photos/ped_1/starts",
            starts_body(&[(pk::PEDESTAL_CLIMB, "Pedestal Route", [0.5, 0.9])]),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (s, _) = call(
            &admin,
            "PUT",
            "/api/photos/west_1/starts",
            starts_body(&[(pk::WEST_CLIMB, "Other Side", [0.5, 0.9])]),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(c.st.sidecar("west_1").is_none());
    }

    #[tokio::test]
    async fn the_desk_saves_a_start_only_line_but_not_an_empty_one() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        sc["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 0.9]]
        }]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(sc.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let mut empty = out["sidecar"].clone();
        empty["lines"][0]["points"] = serde_json::json!([]);
        let (s, out) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/annotation",
            Some(empty.to_string()),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(out["issues"][0]["at"], "lines[0].points");
    }

    #[tokio::test]
    async fn drawables_list_tags_starts_and_drawn_climbs_in_the_viewers_crags() {
        let f = fixture();
        let (_, a) = call(&f.app, "GET", "/api/photos/flat_1/annotation", None).await;
        let mut sc = a["sidecar"].clone();
        sc["lines"] = serde_json::json!([
            {"climb_uuid": pk::BIG_FLAT_IRON, "climb_name": "Big Flat Iron", "points": [[0.4, 0.9], [0.45, 0.3]]},
            // A start only, tapped at the crag (written straight to the store).
            {"climb_uuid": pk::THE_FLATIRON, "climb_name": "The Flatiron", "points": [[0.6, 0.9]]}
        ]);
        f.state
            .store
            .put_sidecar("flat_1", &sc.to_string(), false)
            .unwrap();
        let all = f.state.drawables(&Crags::All);
        assert_eq!(
            all,
            [Drawable {
                id: "flat_1".into(),
                area: Some(pk::FLATIRON.into()),
                tagged: vec![pk::BIG_FLAT_IRON.into(), pk::THE_FLATIRON.into()],
                starts: vec![pk::THE_FLATIRON.into()],
                drawn: vec![pk::BIG_FLAT_IRON.into()],
                captured_at: Some("2026-12-02T16:19:23Z".into()),
            }]
        );
        assert!(
            f.state
                .drawables(&Crags::Within(vec![pk::PEDESTAL.to_string()]))
                .is_empty(),
            "not their crag"
        );
    }

    #[tokio::test]
    async fn a_crag_admin_notes_only_photos_in_their_crags() {
        let c = crag();
        let admin = as_crag_admin(&c, &[pk::PEDESTAL]);
        let (s, _) = call(
            &admin,
            "PUT",
            "/api/photos/ped_1/note",
            note_body("pedestal"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, _, _) = send_bytes(
            &admin,
            "PUT",
            "/api/photos/ped_1/voice",
            Some("audio/webm"),
            webm(10),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        for (m, u) in [
            ("PUT", "/api/photos/west_1/note"),
            ("PUT", "/api/photos/west_1/voice"),
            ("GET", "/api/photos/west_1/voice"),
            ("DELETE", "/api/photos/west_1/voice"),
        ] {
            let body = if u.ends_with("note") {
                note_body("x").unwrap().into_bytes()
            } else {
                webm(10)
            };
            let (s, _, _) = send_bytes(&admin, m, u, Some("audio/webm"), body).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{m} {u}");
        }
        let notes = testdb::db(&c.annotations).notes().unwrap();
        assert_eq!(notes.keys().collect::<Vec<_>>(), ["ped_1"]);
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
        assert!(testdb::db(&f.annotations).trash().unwrap().is_empty());
        // Names and the trash aren't sidecars to the checker.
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
        assert!(!testdb::has(&f.annotations, "flat_1"));
        assert_eq!(*saved.lock().unwrap(), 0, "nothing for the index to load");
        let (s, _) = call(&f.app, "POST", "/api/trash/../restore", None).await;
        assert_ne!(s, StatusCode::OK);
        let (s, _) = call(&f.app, "DELETE", "/api/photos/nope", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    /// The server's first start on the database: what was in the old folder
    /// (lines, names, deleted photos) is all there.
    #[tokio::test]
    async fn a_folder_exported_and_imported_again_reads_the_same_on_the_desk() {
        let f = fixture();
        save_one_line(&f, "Big Flat Iron").await;
        let (s, _) = call(
            &f.app,
            "PUT",
            "/api/photos/flat_1/name",
            name_body("Flatiron face"),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let photos = f._dir.path().join("field");
        let reload = |name: &str| {
            let old = f._dir.path().join(format!("{name}-folder"));
            testdb::db(&f.annotations).export_folder(&old).unwrap();
            let db = f._dir.path().join(format!("{name}.db"));
            Store::open(&db).unwrap().import_folder(&old).unwrap();
            app(Arc::new(State::load(&photos, &db, None).unwrap()))
        };
        let (_, list) = call(&reload("a"), "GET", "/api/photos", None).await;
        assert_eq!(list[0]["name"], "Flatiron face");
        assert_eq!(list[0]["lines"], 1);

        let (s, _) = call(&f.app, "DELETE", "/api/photos/flat_1", None).await;
        assert_eq!(s, StatusCode::OK);
        let again = reload("b");
        let (_, list) = call(&again, "GET", "/api/photos", None).await;
        assert_eq!(list, serde_json::json!([]));
        let (_, trash) = call(&again, "GET", "/api/trash", None).await;
        assert_eq!(trash[0]["id"], "flat_1");
        assert_eq!(trash[0]["lines"], 1);
        let (s, _) = call(&again, "POST", "/api/trash/flat_1/restore", None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, list) = call(&again, "GET", "/api/photos", None).await;
        assert_eq!(list[0]["lines"], 1, "restored with its line");
    }

    #[test]
    fn a_trash_record_for_a_photo_that_is_gone_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let annotations = dir.path().join("annotations.db");
        testdb::db(&annotations)
            .trash_photo("ghost", "2026-12-04T15:00:00Z", None)
            .unwrap();
        let st = State::load(&photos, &annotations, None).unwrap();
        assert!(!st.is_deleted("ghost"));
        assert!(
            deleted_ids(&testdb::db(&annotations))
                .unwrap()
                .contains("ghost")
        );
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

    /// One of the people the tests act as, as a request's [`Actor`] names them.
    fn person(c: &Crag, email: &str) -> climbid_engine_topo::db::Person {
        climbid_engine_topo::db::person(&c.st.store().raw(), email).unwrap()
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
        let annotations = dir.path().join("annotations.db");
        testdb::db(&annotations)
            .put_sidecar(
                "gps_1",
                r#"{"schema": "climbid-engine/topo@1",
                "photo": {"id": "gps_1", "width": 40, "height": 30, "gps": [43.41372, -89.71205]},
                "lines": [], "updated_at": "2026-12-04T00:00:00Z"}"#,
                false,
            )
            .unwrap();
        let pack = dir.path().join("pack.db");
        pk::write(&pack);
        let st = Arc::new(
            State::load(&photos, &annotations, Some(&pack))
                .unwrap()
                .with_history(),
        );
        // The people the tests act as.
        for e in ["crag@x", "perry@x"] {
            climbid_engine_topo::db::add_test_user(&st.store().raw(), e).unwrap();
        }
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
        let saved = Sidecar::from_json(&testdb::text(&c.annotations, "none_1")).unwrap();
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
                ("GET", format!("/api/photos/{id}/history"), None),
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
        assert!(!testdb::has(&c.annotations, "west_1"));
        assert!(!!testdb::db(&c.annotations).names().unwrap().is_empty());
        assert!(!!testdb::db(&c.annotations).areas().unwrap().is_empty());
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

    /// Saves these (climb, name) lines on photo `id` with the unscoped desk.
    async fn draw(c: &Crag, id: &str, lines: &[(&str, &str)]) {
        let desk = app(c.st.clone());
        let (_, a) = call(&desk, "GET", &format!("/api/photos/{id}/annotation"), None).await;
        let mut sc = a["sidecar"].clone();
        sc["lines"] = lines
            .iter()
            .enumerate()
            .map(|(i, (climb, name))| {
                let x = 0.2 + 0.1 * i as f64;
                serde_json::json!({"climb_uuid": climb, "climb_name": name,
                                   "points": [[x, 0.9], [x, 0.2]]})
            })
            .collect();
        let uri = format!("/api/photos/{id}/annotation");
        let (s, out) = call(&desk, "PUT", &uri, Some(sc.to_string())).await;
        assert_eq!(s, StatusCode::OK, "{id}: {out}");
    }

    #[tokio::test]
    async fn a_line_checked_at_the_crag_shows_until_it_changes_and_can_be_cleared() {
        let c = crag();
        draw(
            &c,
            "flat_1",
            &[
                (pk::BIG_FLAT_IRON, "Big Flat Iron"),
                (pk::THE_FLATIRON, "The Flatiron"),
            ],
        )
        .await;
        let east = as_crag_admin(&c, &[pk::PARK]).layer(Extension(Actor(person(&c, "crag@x"))));
        let uri = format!("/api/photos/flat_1/checks/{}", pk::BIG_FLAT_IRON);
        let today = &folder::now_rfc3339()[..10];
        let (s, out) = call(
            &east,
            "PUT",
            &uri,
            Some(format!(r#"{{"checked_on": "{today}"}}"#)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            out,
            serde_json::json!({"checked_on": today, "by": "crag@x", "current": true})
        );
        let check_of = |list: &serde_json::Value, climb: &str| {
            list.as_array()
                .unwrap()
                .iter()
                .find(|o| o["climb_uuid"] == climb)
                .unwrap()
                .get("check")
                .cloned()
        };
        let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
        assert_eq!(check_of(&list, pk::BIG_FLAT_IRON).unwrap()["current"], true);
        assert_eq!(
            check_of(&list, pk::THE_FLATIRON),
            None,
            "only the one checked"
        );

        // Checked again on another day: the newer check replaces it.
        let (s, _) = call(
            &east,
            "PUT",
            &uri,
            Some(r#"{"checked_on": "2026-11-30"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
        assert_eq!(
            check_of(&list, pk::BIG_FLAT_IRON).unwrap()["checked_on"],
            "2026-11-30"
        );

        // Redrawn from memory: the check was of the old line.
        draw(
            &c,
            "flat_1",
            &[
                (pk::THE_FLATIRON, "The Flatiron"),
                (pk::BIG_FLAT_IRON, "Big Flat Iron"),
            ],
        )
        .await;
        let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
        let check = check_of(&list, pk::BIG_FLAT_IRON).unwrap();
        assert_eq!(check["current"], false);
        assert_eq!(check["checked_on"], "2026-11-30", "still says when");

        // Cleared (checked by mistake): gone, and clearing again finds nothing.
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (_, list) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
        assert_eq!(check_of(&list, pk::BIG_FLAT_IRON), None);
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_check_needs_a_real_day_a_saved_line_and_a_photo_in_your_crags() {
        let c = crag();
        draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
        draw(&c, "west_1", &[(pk::WEST_CLIMB, "Other Side")]).await;
        let east = as_crag_admin(&c, &[pk::PARK]);
        let uri = format!("/api/photos/flat_1/checks/{}", pk::BIG_FLAT_IRON);
        let future = &folder::rfc3339(now_secs() + 3 * 86_400)[..10];
        for (what, body) in [
            ("not json", "today".to_string()),
            ("no day", "{}".to_string()),
            (
                "unknown field",
                r#"{"checked_on": "2026-12-01", "x": 1}"#.to_string(),
            ),
            ("not a date", r#"{"checked_on": "yesterday"}"#.to_string()),
            ("slashes", r#"{"checked_on": "2026/12/01"}"#.to_string()),
            (
                "time too",
                r#"{"checked_on": "2026-12-01T10:00:00Z"}"#.to_string(),
            ),
            ("month 13", r#"{"checked_on": "2026-13-01"}"#.to_string()),
            ("31 November", r#"{"checked_on": "2026-11-31"}"#.to_string()),
            (
                "29 Feb, no leap",
                r#"{"checked_on": "2026-02-29"}"#.to_string(),
            ),
            ("before 2020", r#"{"checked_on": "2019-12-31"}"#.to_string()),
            ("future", format!(r#"{{"checked_on": "{future}"}}"#)),
            ("a number", r#"{"checked_on": 20261201}"#.to_string()),
        ] {
            let (s, out) = call(&east, "PUT", &uri, Some(body)).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{what}: {out}");
        }
        // No line for that climb on the photo, or no saved lines at all.
        let (s, out) = call(
            &east,
            "PUT",
            &format!("/api/photos/flat_1/checks/{}", pk::THE_FLATIRON),
            Some(r#"{"checked_on": "2026-12-01"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{out}");
        let (s, _) = call(
            &east,
            "PUT",
            "/api/photos/ped_1/checks/local:anything",
            Some(r#"{"checked_on": "2026-12-01"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Another crag's photo: refused, to check and to clear.
        let west = format!("/api/photos/west_1/checks/{}", pk::WEST_CLIMB);
        let (s, _) = call(
            &east,
            "PUT",
            &west,
            Some(r#"{"checked_on": "2026-12-01"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _) = call(&east, "DELETE", &west, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // A photo that isn't there.
        let (s, _) = call(
            &east,
            "PUT",
            "/api/photos/nope/checks/x",
            Some(r#"{"checked_on": "2026-12-01"}"#.into()),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        // Nothing was recorded by any of it.
        for id in ["flat_1", "ped_1", "west_1"] {
            assert!(c.st.store.checks_of_photo(id).unwrap().is_empty(), "{id}");
        }
        // Leap day and a 29 February that exists are fine; so is tomorrow (UTC+).
        let tomorrow = &folder::rfc3339(now_secs() + 86_400)[..10];
        for day in ["2024-02-29", "2020-01-01", tomorrow] {
            let (s, out) = call(
                &east,
                "PUT",
                &uri,
                Some(format!(r#"{{"checked_on": "{day}"}}"#)),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{day}: {out}");
        }
    }

    /// Marks photo `id` as a test photo with these hand-drawn lines.
    async fn draw_test(c: &Crag, id: &str, lines: &[(&str, &str)]) {
        draw(c, id, lines).await;
        let desk = app(c.st.clone());
        let uri = format!("/api/photos/{id}/annotation");
        let (_, a) = call(&desk, "GET", &uri, None).await;
        let mut sc = a["sidecar"].clone();
        sc["photo"]["role"] = "test".into();
        let (s, out) = call(&desk, "PUT", &uri, Some(sc.to_string())).await;
        assert_eq!(s, StatusCode::OK, "{out}");
    }

    #[tokio::test]
    async fn the_gold_set_counts_test_photos_with_lines_a_person_drew_per_formation() {
        let c = crag();
        draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
        // ped_1 is a test photo: one line drawn by hand, one carried onto it
        // by hand-editing its origin (as an old carry would have left it).
        draw_test(
            &c,
            "ped_1",
            &[("local:ped-a", "Ped A"), ("local:ped-b", "Ped B")],
        )
        .await;
        c.st.record_origins(&[Origin {
            photo_id: "ped_1".into(),
            climb_uuid: "local:ped-b".into(),
            kind: "redrawn".into(),
            from_photo: Some("flat_1".into()),
            by: None,
            approved_by: None,
            at: folder::now_rfc3339(),
            seq: 0,
            method: Some("carried".into()),
        }]);
        draw_test(&c, "west_1", &[(pk::WEST_CLIMB, "Other Side")]).await;

        let everyone = app(c.st.clone());
        let (s, out) = call(&everyone, "GET", "/api/gold", None).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["per_area"], GOLD_PER_AREA);
        let row = |out: &serde_json::Value, photo_area: &str| {
            out["areas"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["area_uuid"] == photo_area)
                .cloned()
        };
        let area_of = |id: &str| c.st.entry(id).ok().unwrap().area.unwrap().uuid;
        let ped = row(&out, &area_of("ped_1")).unwrap();
        assert_eq!(ped["test_photos"], 1);
        assert_eq!(ped["gold_photos"], 1);
        assert_eq!(ped["gold_lines"], 1, "the carried line isn't gold");
        assert_eq!(ped["not_gold_lines"], 1);
        let flat = row(&out, &area_of("flat_1")).unwrap();
        assert_eq!(
            (flat["references"].as_u64(), flat["test_photos"].as_u64()),
            (Some(1), Some(0))
        );
        assert!(row(&out, &area_of("west_1")).is_some());
        // Short formations (fewer than two gold photos) come first: all of them here.
        assert!(
            out["areas"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["gold_photos"].as_u64().unwrap() < GOLD_PER_AREA as u64)
        );

        // A crag admin sees their own crags only.
        let east = as_crag_admin(&c, &[pk::PARK]);
        let (_, mine) = call(&east, "GET", "/api/gold", None).await;
        assert!(row(&mine, &area_of("west_1")).is_none());
        assert!(row(&mine, &area_of("ped_1")).is_some());
        let none = as_crag_admin(&c, &[]);
        let (s, nothing) = call(&none, "GET", "/api/gold", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(nothing["areas"], serde_json::json!([]));
    }

    const LOCAL: &str = "local:pedestal-route";

    fn line_ids(c: &Crag, id: &str) -> Vec<(String, String)> {
        c.st.read_sidecar(id)
            .unwrap()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| (l.climb_uuid, l.climb_name))
            .collect()
    }

    #[tokio::test]
    async fn an_alias_moves_a_local_climbs_lines_on_its_crag_and_maps_later_saves() {
        let c = crag();
        // Drawn before OpenBeta listed it: on ped_1 alone, on flat_1 beside a
        // line already under the OpenBeta id, and a same-named local climb on
        // West Bluff, another crag.
        draw(&c, "ped_1", &[(LOCAL, "Pedestal Route")]).await;
        draw(
            &c,
            "flat_1",
            &[
                (LOCAL, "Pedestal Route"),
                (pk::PEDESTAL_CLIMB, "Pedestal Route"),
            ],
        )
        .await;
        draw(&c, "west_1", &[(LOCAL, "Pedestal Route")]).await;
        let today = &folder::now_rfc3339()[..10];
        let check_uri = format!("/api/photos/ped_1/checks/{LOCAL}");
        let everyone = app(c.st.clone()).layer(Extension(Actor(person(&c, "perry@x"))));
        let (s, _) = call(
            &everyone,
            "PUT",
            &check_uri,
            Some(format!(r#"{{"checked_on": "{today}"}}"#)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        // The list shows the local climb and the OpenBeta climb of the same name.
        let (s, list) = call(&everyone, "GET", "/api/aliases", None).await;
        assert_eq!(s, StatusCode::OK, "{list}");
        assert_eq!(list["aliases"], serde_json::json!([]));
        let local = &list["local"][0];
        assert_eq!(local["local_uuid"], LOCAL);
        assert_eq!(local["photos"], 3);
        assert_eq!(local["candidates"][0]["climb_uuid"], pk::PEDESTAL_CLIMB);
        assert_eq!(local["candidates"].as_array().unwrap().len(), 1);

        let east = as_crag_admin(&c, &[pk::PARK]).layer(Extension(Actor(person(&c, "crag@x"))));
        let uri = format!("/api/aliases/{LOCAL}");
        let (s, out) = call(
            &east,
            "PUT",
            &uri,
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["moved"], serde_json::json!(["ped_1"]));
        assert_eq!(out["both"], serde_json::json!(["flat_1"]));
        assert_eq!(out["alias"]["by"], "crag@x");
        // Moved, with the pack's name, the old version kept; its check and
        // origin moved too.
        assert_eq!(
            line_ids(&c, "ped_1"),
            [(pk::PEDESTAL_CLIMB.to_string(), "Pedestal Route".to_string())]
        );
        assert!(!testdb::history(&c.annotations, "ped_1").is_empty());
        let checks = c.st.store.checks_of_photo("ped_1").unwrap();
        assert!(checks.contains_key(pk::PEDESTAL_CLIMB) && !checks.contains_key(LOCAL));
        assert_eq!(
            c.st.store.origins_of_photo("ped_1").unwrap()[0].climb_uuid,
            pk::PEDESTAL_CLIMB
        );
        // A photo with both lines keeps both; the other crag's photo is untouched.
        assert_eq!(line_ids(&c, "flat_1").len(), 2);
        assert_eq!(line_ids(&c, "west_1")[0].0, LOCAL);

        // Later saves that still send the local id (an old draft, say) land
        // under the OpenBeta id on that crag, and stay local elsewhere.
        draw(&c, "flat_1", &[(LOCAL, "Pedestal Route")]).await;
        assert_eq!(line_ids(&c, "flat_1")[0].0, pk::PEDESTAL_CLIMB);
        draw(&c, "west_1", &[(LOCAL, "Pedestal Route")]).await;
        assert_eq!(line_ids(&c, "west_1")[0].0, LOCAL);

        // Listed for the crag admin; removing it keeps the moved lines.
        let (_, list) = call(&east, "GET", "/api/aliases", None).await;
        assert_eq!(list["aliases"][0]["climb_uuid"], pk::PEDESTAL_CLIMB);
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(line_ids(&c, "ped_1")[0].0, pk::PEDESTAL_CLIMB);
    }

    #[tokio::test]
    async fn an_alias_needs_a_local_climb_a_pack_climb_and_your_crag() {
        let c = crag();
        draw(&c, "west_1", &[("local:other-side", "Other Side")]).await;
        let east = as_crag_admin(&c, &[pk::PARK]);
        let put = |local: &str, body: &str| {
            let east = east.clone();
            let uri = format!("/api/aliases/{local}");
            let body = body.to_string();
            async move { call(&east, "PUT", &uri, Some(body)).await }
        };
        let ok_body = format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB);
        for (what, local, body, want) in [
            (
                "not local",
                pk::BIG_FLAT_IRON.to_string(),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "bare local:",
                "local:".to_string(),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "too long",
                format!("local:{}", "x".repeat(200)),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "not json",
                LOCAL.to_string(),
                "x".to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "unknown field",
                LOCAL.to_string(),
                format!(r#"{{"climb_uuid": "{}", "x": 1}}"#, pk::PEDESTAL_CLIMB),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "not in the pack",
                LOCAL.to_string(),
                r#"{"climb_uuid": "nope"}"#.to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "to another local",
                LOCAL.to_string(),
                r#"{"climb_uuid": "local:x"}"#.to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "another crag's climb",
                "local:other-side".to_string(),
                format!(r#"{{"climb_uuid": "{}"}}"#, pk::WEST_CLIMB),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let (s, out) = put(&local, &body).await;
            assert_eq!(s, want, "{what}: {out}");
        }
        assert!(c.st.store.aliases().unwrap().is_empty(), "nothing recorded");
        assert_eq!(line_ids(&c, "west_1")[0].0, "local:other-side");
        // A super admin sets the West Bluff one; the East Bluff admin can't
        // see or remove it.
        let everyone = app(c.st.clone());
        let (s, _) = call(
            &everyone,
            "PUT",
            "/api/aliases/local:other-side",
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::WEST_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(line_ids(&c, "west_1")[0].0, pk::WEST_CLIMB);
        let (_, list) = call(&east, "GET", "/api/aliases", None).await;
        assert_eq!(list["aliases"], serde_json::json!([]));
        assert_eq!(list["local"], serde_json::json!([]), "west_1 isn't theirs");
        let (s, _) = call(&east, "DELETE", "/api/aliases/local:other-side", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(c.st.store.aliases().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_a_pack_no_alias_can_be_set() {
        let f = fixture_with(|s| s);
        let no_pack = State::load(
            &f.state.folder().root.clone(),
            &f.annotations.with_file_name("other.db"),
            None,
        )
        .unwrap();
        let app = app(Arc::new(no_pack));
        let (s, out) = call(
            &app,
            "PUT",
            "/api/aliases/local:x",
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    }

    #[test]
    fn same_name_ignores_case_spaces_and_punctuation() {
        assert!(same_name("Pedestal Route", "pedestal  route"));
        assert!(same_name("Bill's Crack!", "bills crack"));
        assert!(!same_name("Pedestal Route", "Pedestal Route Direct"));
        assert!(!same_name("", ""));
        assert!(!same_name("!!", "??"));
    }

    #[test]
    fn check_day_accepts_real_days_up_to_tomorrow() {
        // 2026-12-08T20:00:00Z
        let now = 1_796_760_000;
        assert_eq!(&folder::rfc3339(now)[..10], "2026-12-08");
        assert!(check_day("2026-12-08", now).is_ok());
        assert!(check_day("2026-12-09", now).is_ok());
        assert!(check_day("2026-12-10", now).is_err());
        assert!(check_day("2100-02-29", now).is_err(), "not a leap year");
        assert!(check_day("2000-02-29", now).is_err(), "before 2020");
        assert!(check_day("2024-02-29", now).is_ok());
        assert!(check_day("2026-1-08", now).is_err());
        assert!(check_day("2026-+1-08", now).is_err());
        assert!(check_day("", now).is_err());
    }

    #[tokio::test]
    async fn a_crag_admin_finds_lines_and_their_origins_in_their_crags_only() {
        let c = crag();
        const SHARED: &str = "local:shared-crack";
        draw(&c, "flat_1", &[(pk::BIG_FLAT_IRON, "Big Flat Iron")]).await;
        draw(&c, "ped_1", &[(SHARED, "Shared Crack")]).await;
        draw(
            &c,
            "west_1",
            &[(pk::WEST_CLIMB, "Other Side"), (SHARED, "Shared Crack")],
        )
        .await;
        let east = as_crag_admin(&c, &[pk::PARK]);
        let everyone = app(c.st.clone());
        let found = |v: &serde_json::Value| -> Vec<(String, u64)> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|x| {
                    (
                        x["uuid"].as_str().unwrap().to_string(),
                        x["photos"].as_u64().unwrap(),
                    )
                })
                .collect()
        };

        // Searching: West Bluff's climb isn't found, and a climb on both crags
        // counts only the East Bluff photo.
        let (s, all) = call(&east, "GET", "/api/lines?q=", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            found(&all),
            vec![(pk::BIG_FLAT_IRON.to_string(), 1), (SHARED.to_string(), 1)]
        );
        let (_, other) = call(&east, "GET", "/api/lines?q=other", None).await;
        assert_eq!(other, serde_json::json!([]));
        // A super admin finds everything.
        let (_, all) = call(&everyone, "GET", "/api/lines?q=", None).await;
        assert_eq!(
            found(&all),
            vec![
                (pk::BIG_FLAT_IRON.to_string(), 1),
                (pk::WEST_CLIMB.to_string(), 1),
                (SHARED.to_string(), 2)
            ]
        );

        // A climb's photos: only theirs, even asking for the other crag's climb.
        let photos = |v: &serde_json::Value| -> Vec<String> {
            v["photos"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["photo_id"].as_str().unwrap().to_string())
                .collect()
        };
        let (s, shared) = call(&east, "GET", &format!("/api/lines/{SHARED}"), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(photos(&shared), ["ped_1"]);
        let (_, west) = call(
            &east,
            "GET",
            &format!("/api/lines/{}", pk::WEST_CLIMB),
            None,
        )
        .await;
        assert_eq!(photos(&west), Vec::<String>::new());
        let (_, shared) = call(&everyone, "GET", &format!("/api/lines/{SHARED}"), None).await;
        let mut both = photos(&shared);
        both.sort();
        assert_eq!(both, ["ped_1", "west_1"]);

        // A photo's origins: theirs yes, the other crag's and unplaced ones no.
        let (s, mine) = call(&east, "GET", "/api/photos/flat_1/origins", None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(mine[0]["climb_uuid"], pk::BIG_FLAT_IRON);
        for (id, why) in [
            ("west_1", "isn't one of your crags"),
            ("none_1", "has no area yet"),
        ] {
            let (s, out) = call(&east, "GET", &format!("/api/photos/{id}/origins"), None).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{id}: {out}");
            assert!(out["error"].as_str().unwrap().contains(why), "{out}");
        }
        let (s, _) = call(&everyone, "GET", "/api/photos/west_1/origins", None).await;
        assert_eq!(s, StatusCode::OK);
        // No crags at all: nothing found anywhere.
        let none = as_crag_admin(&c, &[]);
        let (_, all) = call(&none, "GET", "/api/lines?q=", None).await;
        assert_eq!(all, serde_json::json!([]));
        let (_, shared) = call(&none, "GET", &format!("/api/lines/{SHARED}"), None).await;
        assert_eq!(photos(&shared), Vec::<String>::new());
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
        assert!(!!testdb::db(&c.annotations).areas().unwrap().is_empty());

        // Between their walls: done, the sidecar follows, its old version is kept.
        let (s, out) = call(&mine, "PUT", "/api/photos/ped_1/area", area(pk::FLATIRON)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["area"]["name"], "4. Flatiron");
        assert_eq!(out["area_from"], "desk");
        let saved = |id: &str| Sidecar::from_json(&testdb::text(&c.annotations, id)).unwrap();
        assert_eq!(
            saved("ped_1").photo.area_uuid.as_deref(),
            Some(pk::FLATIRON)
        );
        assert_eq!(saved("ped_1").lines.len(), 1, "lines untouched");
        assert!(!testdb::history(&c.annotations, "ped_1").is_empty());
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
        assert!(testdb::db(&c.annotations).areas().unwrap().is_empty());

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

/// Reading the annotations database in tests, through a second connection.
#[cfg(test)]
pub(crate) mod testdb {
    use climbid_engine_topo::store::Store;
    use std::path::Path;

    pub fn db(path: &Path) -> Store {
        Store::open(path).unwrap()
    }

    /// Photo `id`'s stored sidecar; panics when it has none.
    pub fn text(path: &Path, id: &str) -> String {
        db(path)
            .sidecar_json(id)
            .unwrap()
            .unwrap_or_else(|| panic!("no sidecar for {id}"))
    }

    pub fn has(path: &Path, id: &str) -> bool {
        db(path).sidecar_json(id).unwrap().is_some()
    }

    /// Photo `id`'s earlier versions, oldest first.
    pub fn history(path: &Path, id: &str) -> Vec<String> {
        db(path)
            .history(id)
            .unwrap()
            .into_iter()
            .map(|v| v.json)
            .collect()
    }
}
