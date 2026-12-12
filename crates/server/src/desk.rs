//! `climbid-engine desk`: a local web server for drawing route lines on reference photos.
//!
//! All reading, checking and writing of sidecars happens here. The page in
//! `web/` only handles pointer input and draws the overlay.

use anyhow::{Context, Result};
use axum::Extension;
use axum::extract::State as AxState;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::folder::{self, Folder, PhotoEntry};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::store::{Note, Store, Trashed};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

mod aliases;
mod annotation;
mod areas;
mod carry;
mod checks;
mod climbs;
mod gold;
mod history;
mod notes;
mod origins;
mod photos;
mod starts;
#[cfg(test)]
mod test_fixtures;
mod thumbs;

use aliases::{delete_alias, list_aliases, put_alias};
pub use annotation::{LINE_METHODS_HEADER, line_methods, method_of, version_of};
use annotation::{get_annotation, put_annotation};
pub use areas::{AreaChoice, area_choices};
use areas::{list_areas, put_area};
use carry::{carry_lines, confirm_guesses};
pub use checks::check_day;
use checks::{delete_check, put_check};
use climbs::{all_climbs, climb_lines, find_lines, photo_climbs, search_climbs};
use gold::gold_set;
pub use gold::{GOLD_PER_AREA, GoldArea, GoldOut};
pub use history::HISTORY_SHOWN;
use history::photo_history;
pub use notes::{MAX_NOTE_CHARS, MAX_VOICE_BYTES, MAX_VOICE_MS};
use notes::{delete_voice, get_voice, put_note, put_voice};
use origins::photo_origins;
pub use origins::{CheckOut, GUESSES, LineOrigin, OriginOut};
use photos::{delete_photo, list_photos, list_trash, photo_image, put_name, restore_photo};
use starts::put_starts;
pub use starts::{MAX_START_NAME, MAX_STARTS};

pub const INDEX_HTML: &str = include_str!("../web/index.html");
/// The desk page's scripts (`web/desk/`), in the order `index.html` loads them,
/// served at `desk/<name>`. Classic scripts sharing one global scope, split by
/// feature; `main.js` wires the page up.
pub const DESK_SCRIPTS: [(&str, &str); 14] = [
    ("state.js", include_str!("../web/desk/state.js")),
    ("server.js", include_str!("../web/desk/server.js")),
    ("carry.js", include_str!("../web/desk/carry.js")),
    ("save.js", include_str!("../web/desk/save.js")),
    ("edit.js", include_str!("../web/desk/edit.js")),
    ("pointer.js", include_str!("../web/desk/pointer.js")),
    ("walk.js", include_str!("../web/desk/walk.js")),
    ("pieces.js", include_str!("../web/desk/pieces.js")),
    ("draw.js", include_str!("../web/desk/draw.js")),
    ("list.js", include_str!("../web/desk/list.js")),
    ("walls.js", include_str!("../web/desk/walls.js")),
    ("faces.js", include_str!("../web/desk/faces.js")),
    ("checks.js", include_str!("../web/desk/checks.js")),
    ("main.js", include_str!("../web/desk/main.js")),
];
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

/// See [`State::pack_uses`]: photo ids by climb uuid and by area uuid.
#[derive(Default, Debug)]
pub struct PackUses {
    pub climbs: BTreeMap<String, Vec<String>>,
    pub areas: BTreeMap<String, Vec<String>>,
}

pub struct State {
    /// The photos. Web capture adds to it while serving.
    folder: RwLock<Folder>,
    /// Sidecars, their history, names, desk-set areas and deleted photos.
    store: Arc<Store>,
    /// The climbid-data pack. A super admin can swap in a newer one while the
    /// server runs (see `pack_update.rs`), so readers take a cheap `Arc` copy.
    pack: RwLock<Option<Arc<Pack>>>,
    /// Photo facts by id. Reading one hashes a 5 MB file, so keep them.
    facts: Mutex<HashMap<String, PhotoFacts>>,
    /// Small thumbnails for the photo list, made on first ask.
    thumbs: thumbs::Thumbs,
    /// Keep the previous version of a sidecar in the store's history on save.
    keep_history: bool,
    on_save: Option<SaveHook>,
    on_remove: Option<RemoveHook>,
    /// Set once the server around this desk exists.
    on_edit: Mutex<Option<EditHook>>,
    /// Carries a face's key lines onto its angles. Set once the server exists;
    /// the local desk has none, so faces there only group photos.
    on_face: Mutex<Option<crate::faces::FaceHook>>,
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
            pack: RwLock::new(pack.map(Arc::new)),
            facts: Mutex::default(),
            thumbs: thumbs::Thumbs::new(),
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
            on_face: Mutex::default(),
            statuses: Mutex::default(),
        })
    }

    /// Keeps each sidecar's previous version in the store's history on save.
    #[must_use]
    pub fn with_history(mut self) -> Self {
        self.keep_history = true;
        self
    }

    #[must_use]
    pub fn with_on_save(mut self, hook: SaveHook) -> Self {
        self.on_save = Some(hook);
        self
    }

    /// Sets (or replaces) the hook for lines changed by a desk save.
    pub fn set_on_edit(&self, hook: EditHook) {
        *self
            .on_edit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Sets (or replaces) the hook that carries a face's key lines onto its angles.
    pub fn set_on_face(&self, hook: crate::faces::FaceHook) {
        *self
            .on_face
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Asks for face `face`'s key lines to be carried onto its angles (see
    /// [`crate::faces::FaceHook`]). Whether anything will carry them.
    pub fn face_changed(&self, face: &str, only: Option<Vec<String>>, replace_drawn: bool) -> bool {
        let hook = self
            .on_face
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        hook.is_some_and(|h| {
            h(face.to_string(), only, replace_drawn);
            true
        })
    }

    #[must_use]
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
                let lines = sidecar.map_or_default(|s| s.lines);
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
        self.folder
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            .place(&mut entry, self.pack().as_deref(), sidecar.as_ref());
        let mut f = self
            .folder
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    fn areas_mut(&self) -> std::sync::RwLockWriteGuard<'_, AreaBook> {
        self.areas
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn area_from(&self, id: &str) -> Option<AreaFrom> {
        let b = self
            .areas
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let pack = self.pack()?;
        climbs
            .iter()
            .find_map(|c| pack.climbs.get(*c))
            .map(|c| c.area_uuid.clone())
            .or_else(|| pack.nearest_area(gps?))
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
        if crags.allows(self.pack().as_deref(), area) {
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
        self.writes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Taken before `writes` whenever both are held.
    pub fn lock_edits(&self) -> std::sync::MutexGuard<'_, ()> {
        self.edits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn note(&self, id: &str) -> Note {
        self.notes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    fn name(&self, id: &str) -> Option<String> {
        self.names
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    pub fn has_pack(&self) -> bool {
        self.pack().is_some()
    }

    /// The climbid-data pack, when the server has one. A copy of the handle:
    /// a pack swapped in meanwhile doesn't change it.
    pub fn pack(&self) -> Option<Arc<Pack>> {
        self.pack
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Puts `pack` in place of the current one, for every request from now on.
    /// Photos with no area yet get another try at one, areas set on the desk
    /// take their names from it, and the photo list's statuses, which checked
    /// climb ids against the old pack, are forgotten. Areas found before keep
    /// what was found, as they would over a restart.
    pub fn set_pack(&self, pack: Pack) {
        let pack = Arc::new(pack);
        *self
            .pack
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pack.clone());
        {
            // Same order as `add_photo`: areas, then the folder.
            let mut book = self.areas_mut();
            let mut f = self
                .folder
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for entry in f.photos.values_mut() {
                let sidecar = self.read_sidecar(&entry.id).ok().flatten();
                book.place(entry, Some(&pack), sidecar.as_ref());
            }
        }
        self.statuses().clear();
    }

    /// Which climbs and areas the desk's photos use, each with the photos that
    /// use it: climbs drawn, started or tagged on a photo, and each photo's area.
    /// A pack that drops one of these would leave those photos pointing at
    /// nothing.
    pub fn pack_uses(&self) -> PackUses {
        let mut uses = PackUses::default();
        for d in self.drawables(&Crags::All) {
            let climbs: BTreeSet<&String> =
                d.tagged.iter().chain(&d.starts).chain(&d.drawn).collect();
            for c in climbs {
                uses.climbs.entry(c.clone()).or_default().push(d.id.clone());
            }
            if let Some(a) = d.area {
                uses.areas.entry(a).or_default().push(d.id.clone());
            }
        }
        for v in uses.climbs.values_mut().chain(uses.areas.values_mut()) {
            v.sort();
        }
        uses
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
        .or_else(|| pack.nearest_area(gps?).map(|a| (a, AreaFrom::Gps)))?;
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
        if state.has_pack() {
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
    let mut router = Router::new();
    for (name, js) in DESK_SCRIPTS {
        router = router.route(
            &at(&format!("/desk/{name}")),
            get(move || async move { ([(header::CONTENT_TYPE, "text/javascript")], js) }),
        );
    }
    router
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
            &at("/desk.css"),
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], DESK_CSS) }),
        )
        // The route-line module (rock pieces to a mask, issue 183), beside the
        // page so the desk works wherever it's mounted.
        .route(
            &at("/lines.js"),
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    crate::web::LINES_JS,
                )
            }),
        )
        .route(
            &at("/lines-glue.js"),
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    crate::web::LINES_GLUE_JS,
                )
            }),
        )
        .route(
            &at("/trace-worker.js"),
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    crate::web::TRACE_WORKER_JS,
                )
            }),
        )
        .route(
            &at("/lines.wasm"),
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/wasm")],
                    crate::web::LINES_WASM,
                )
            }),
        )
        .route(&at("/api/photos"), get(list_photos))
        .route(&at("/api/photos/{id}/image"), get(photo_image))
        .route(&at("/api/photos/{id}/thumb"), get(thumbs::photo_thumb))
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
        .route(
            &at("/api/faces"),
            get(crate::faces::list_faces).post(crate::faces::create_face),
        )
        .route(
            &at("/api/faces/{id}"),
            put(crate::faces::update_face).delete(crate::faces::delete_face),
        )
        .route(&at("/api/faces/{id}/angles"), post(crate::faces::add_angle))
        .route(
            &at("/api/faces/{id}/angles/{photo}"),
            axum::routing::delete(crate::faces::remove_angle),
        )
        .route(
            &at("/api/faces/{id}/recarry"),
            post(crate::faces::recarry_face),
        )
        .with_state(state)
}

pub struct ApiError(StatusCode, String);

impl ApiError {
    pub(crate) fn not_found(m: String) -> Self {
        Self(StatusCode::NOT_FOUND, m)
    }
    pub(crate) fn conflict(m: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, m.into())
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

pub use climbid_engine_topo::pack::{
    AreaClimbs, ClimbRow as ClimbOut, ListedClimb, Listing as AllClimbs, NEAREST_AREA_M,
    PhotoClimbs,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_list_is_newest_first() {
        let photo = |id: &str, at: Option<&str>| PhotoEntry {
            id: id.into(),
            path: PathBuf::default(),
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
}
