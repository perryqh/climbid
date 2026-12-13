//! Climb lists and search for the desk, and where a climb has lines.

use super::origins::LineOrigin;
use super::{
    AllClimbs, ApiError, AreaClimbs, ClimbOut, ListedClimb, PhotoClimbs, Scope, Shared, State,
    crags,
};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State as AxState};
use climbid_engine_topo::folder::{self, PhotoEntry};
use climbid_engine_topo::pack::Pack;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

impl State {
    /// The climb lists for a photo that isn't on the desk: the climbs already on
    /// it, then by formation, as `GET api/photos/{id}/climbs` gives them. With no
    /// `area`, the formation nearest `gps` (within [`NEAREST_AREA_M`]) stands in.
    pub fn climbs_for(
        &self,
        area: Option<&str>,
        gps: Option<[f64; 2]>,
        on_photo: &[String],
    ) -> PhotoClimbs {
        let pack = self.pack();
        let Some(pack) = pack.as_deref() else {
            return PhotoClimbs {
                area_name: None,
                tagged: vec![],
                areas: vec![],
            };
        };
        pack.photo_climbs(area, gps, on_photo)
    }

    /// Every climb and area in the pack, as `GET api/climbs/all` gives them,
    /// for a page that searches and lists climbs in the browser. `None` with no
    /// pack.
    pub fn listing(&self) -> Option<AllClimbs> {
        self.pack().as_deref().map(Pack::listing)
    }

    /// Climbs by name, as the desk's search gives them. Empty with no pack.
    pub fn search(&self, q: &str) -> Vec<ClimbOut> {
        self.pack()
            .as_deref()
            .map_or_default(|p| p.search(q, 30).into_iter().map(ClimbOut::from).collect())
    }
}

pub(super) async fn photo_climbs(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<PhotoClimbs>, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
    let tags: Vec<(String, String)> = entry
        .tagged_climbs
        .iter()
        .map(|t| (t.uuid.clone(), t.name.clone()))
        .collect();
    // Left to right where the pack knows them; tags it doesn't know (or no pack
    // at all) keep their Edit Mode name, in tag order.
    let tagged = st.pack().as_deref().map_or_else(
        || Pack::default().tagged_order(&tags),
        |p| p.tagged_order(&tags),
    );
    let areas = match st.pack().as_deref() {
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
        .map_or_default(|s| s.lines.into_iter().map(|l| l.climb_uuid).collect());
    let gps = if entry.area.is_some() {
        st.facts(entry).ok().and_then(|f| f.gps)
    } else {
        None
    };
    pack.groups(
        entry.area.as_ref().map(|a| a.uuid.as_str()),
        gps,
        &drawn,
        tagged,
    )
}

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    q: String,
}

pub(super) async fn search_climbs(
    AxState(st): Shared,
    Query(q): Query<SearchQuery>,
) -> Json<Vec<ClimbOut>> {
    if let Some(pack) = st.pack().as_deref() {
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
                boulder: false,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out.truncate(30);
    Json(out)
}

/// Climbs by name; areas with no pack are empty and climbs are the ones
/// already tagged somewhere in the folder.
pub(super) async fn all_climbs(AxState(st): Shared) -> Json<AllClimbs> {
    if let Some(pack) = st.pack().as_deref() {
        return Json(pack.listing());
    }
    let mut climbs = {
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
                            boulder: false,
                        },
                        area_uuid: None,
                    });
                }
            }
        }
        v
    };
    climbs.sort_by(|a, b| {
        (a.climb.name.as_str(), a.climb.uuid.as_str())
            .cmp(&(b.climb.name.as_str(), b.climb.uuid.as_str()))
    });
    Json(AllClimbs {
        climbs,
        areas: Vec::new(),
    })
}

/// A climb with lines on photos in the editor's crags.
#[derive(Serialize, Debug)]
pub(super) struct LinedClimb {
    uuid: String,
    name: String,
    /// Photos with a line for it.
    photos: usize,
}

/// Climbs drawn on photos in the editor's crags whose name contains `q`.
pub(super) async fn find_lines(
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
            for l in s.lines.iter().filter(|l| l.is_drawn()) {
                let name = st2
                    .pack()
                    .as_deref()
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
pub(super) struct ClimbLines {
    climb_uuid: String,
    photos: Vec<LineOrigin>,
}

/// Every photo with a line for this climb, and how each stands against the
/// climb's newest line.
pub(super) async fn climb_lines(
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
