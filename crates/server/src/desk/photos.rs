//! The photo list, photo files, display names, and delete, trash and restore.

use super::areas::area_path;
use super::{
    Actor, ApiError, AreaFrom, ListStatus, Scope, Shared, State, clean_name, crags, newest_first,
};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::folder::{self, PhotoEntry};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::store::{Note, VoiceInfo};
use climbid_engine_topo::validate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Serialize)]
pub(super) struct PhotoRow {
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
    /// Its area with every area above it, top first ("East Bluff", then
    /// "4. Flatiron"), so the desk can list photos by place and wall. Just its
    /// area when the pack doesn't know it; empty when it has none.
    area_path: Vec<folder::Tag>,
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
pub(super) async fn list_photos(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Json<Vec<PhotoRow>> {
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
        let pack = self.pack();
        newest_first(photos)
            .into_iter()
            .map(|entry| {
                let area_path = entry.area.as_ref().map_or_else(Vec::new, |area| {
                    match pack.as_deref().map(|p| area_path(p, &area.uuid)) {
                        Some(path) if !path.is_empty() => path,
                        _ => vec![area.clone()],
                    }
                });
                let (status, lines, starts) = self.status(&entry.id);
                let Note { text, voice } = self.note(&entry.id);
                PhotoRow {
                    uploaded_by: uploaders.remove(&entry.id),
                    name: self.name(&entry.id),
                    note: text,
                    voice,
                    area_from: entry.area.as_ref().and(self.area_from(&entry.id)),
                    area_path,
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
    pub(super) fn status(&self, id: &str) -> ListStatus {
        if let Some(&s) = self.statuses().get(id) {
            return s;
        }
        let s = match self.read_sidecar(id) {
            Ok(None) => ("none", 0, 0),
            Err(_) => ("invalid", 0, 0),
            Ok(Some(s)) => {
                let pack = self.pack();
                let ctx = validate::Context {
                    file_stem: Some(id),
                    photo: None,
                    pack: pack.as_deref(),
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
    pub(super) fn forget_status(&self, id: &str) {
        self.statuses().remove(id);
    }

    pub(super) fn statuses(&self) -> std::sync::MutexGuard<'_, HashMap<String, ListStatus>> {
        self.statuses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn cached_statuses(&self) -> usize {
        self.statuses().len()
    }
}

pub(super) async fn photo_image(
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

#[derive(Deserialize)]
struct NameIn {
    /// The new name; empty or missing clears it.
    #[serde(default)]
    name: Option<String>,
}

#[derive(Serialize)]
pub(super) struct NameOut {
    id: String,
    name: Option<String>,
}

/// Gives a photo a display name for the desk list, or clears it. The photo's
/// id, file and sidecar don't change, so matching and lines are untouched.
pub(super) async fn put_name(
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
    let mut names = st
        .names
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    st.store
        .set_name(&id, name.as_deref())
        .map_err(ApiError::internal)?;
    match &name {
        Some(n) => names.insert(id.clone(), n.clone()),
        None => names.remove(&id),
    };
    Ok(Json(NameOut { id, name }))
}

#[derive(Serialize)]
pub(super) struct DeleteOut {
    id: String,
    deleted_at: String,
}

/// Moves a photo to the trash: off the desk and out of matching straight away.
/// Its sidecar moves into the trash record and the photo file stays put, so
/// [`restore_photo`] brings it all back.
pub(super) async fn delete_photo(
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
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .photos
        .remove(&id);
    let deleted_at = record.deleted_at.clone();
    st.trash
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(id.clone(), (entry, record));
    st.forget_status(&id);
    if let Some(hook) = &st.on_remove {
        hook(id.clone());
    }
    eprintln!("desk: deleted {id}");
    Ok(Json(DeleteOut { id, deleted_at }))
}

#[derive(Serialize)]
pub(super) struct TrashRow {
    #[serde(flatten)]
    entry: PhotoEntry,
    name: Option<String>,
    deleted_at: String,
    deleted_by: Option<String>,
    /// Lines in the kept sidecar.
    lines: usize,
}

/// Deleted photos in the editor's crags, most recently deleted first.
pub(super) async fn list_trash(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Json<Vec<TrashRow>> {
    let crags = crags(scope);
    let mut rows: Vec<TrashRow> = st
        .trash
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
pub(super) async fn restore_photo(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<NameOut>, ApiError> {
    let _w = st.lock_writes();
    let Some((entry, record)) = st
        .trash
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&id);
    st.folder
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::app;
    use crate::desk::deleted_ids;
    use crate::desk::test_fixtures::{call, crag, fixture, save_one_line};
    use axum::http::StatusCode;

    #[test]
    fn a_trash_record_for_a_photo_that_is_gone_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        let annotations = dir.path().join("annotations.db");
        crate::testing::db::db(&annotations)
            .trash_photo("ghost", "2026-12-04T15:00:00Z", None)
            .unwrap();
        let st = State::load(&photos, &annotations, None).unwrap();
        assert!(!st.is_deleted("ghost"));
        assert!(
            deleted_ids(&crate::testing::db::db(&annotations))
                .unwrap()
                .contains("ghost")
        );
    }

    #[tokio::test]
    async fn each_listed_photo_names_its_place_and_wall_top_first() {
        let c = crag();
        let (s, list) = call(&app(c.st.clone()), "GET", "/api/photos", None).await;
        assert_eq!(s, StatusCode::OK);
        let path = |id: &str| -> Vec<String> {
            let row = list
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id)
                .unwrap_or_else(|| panic!("{id} not listed: {list}"));
            row["area_path"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(path("flat_1"), ["East Bluff", "4. Flatiron"]);
        assert_eq!(path("ped_1"), ["East Bluff", "05: Pedestal Buttress"]);
        assert_eq!(path("west_1"), ["West Bluff"]);
        assert_eq!(path("none_1"), Vec::<String>::new());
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
}
