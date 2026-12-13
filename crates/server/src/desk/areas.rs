//! Setting a photo's area, and the areas to choose from.

use super::{ApiError, AreaFrom, Scope, Shared, area_tag, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use climbid_engine_store::accounts::Crags;
use climbid_engine_topo::folder;
use climbid_engine_topo::pack::Pack;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Deserialize)]
struct AreaIn {
    /// An `OpenBeta` area uuid; null or missing goes back to the area worked out
    /// for the photo.
    #[serde(default)]
    area_uuid: Option<String>,
}

#[derive(Serialize)]
pub(super) struct AreaOut {
    id: String,
    area: Option<folder::Tag>,
    area_from: Option<AreaFrom>,
    /// Its area with every area above it, top first, as the photo list has it.
    area_path: Vec<folder::Tag>,
}

/// Sets the area a photo is in (needs the pack), or with `null` goes back to the
/// one worked out for it. A crag admin can only move a photo between their own
/// crags. The sidecar, if any, is saved again with the new `area_uuid` (keeping
/// its previous version), so identify names the new wall.
pub(super) async fn put_area(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<AreaOut>, ApiError> {
    let input: AreaIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let crags = crags(scope);
    let pack = st.pack();
    let Some(pack) = pack.as_deref() else {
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .photos
            .insert(id.clone(), entry);
    }
    // A photo put on a boulder is saved even with nothing on it yet, so
    // identify can name the boulder from it straight away.
    let saved = st.read_sidecar(&id).ok().flatten();
    let on_boulder = area.as_deref().is_some_and(|a| pack.is_boulder_area(a));
    let sidecar = match saved {
        Some(s) => Some(s),
        None if on_boulder => {
            let entry = st.entry(&id)?;
            Some(folder::template(&entry, &st.facts(&entry)?))
        }
        None => None,
    };
    if let Some(sidecar) = sidecar {
        match st.save_sidecar(&id, sidecar)? {
            Ok(_) => {}
            Err(issues) => eprintln!("desk: {id} area set, sidecar not saved: {issues:?}"),
        }
    }
    let entry = st.entry(&id)?;
    eprintln!("desk: area of {id} set");
    let area_path = match (&entry.area, st.pack().as_deref()) {
        (Some(a), Some(pack)) => area_path(pack, &a.uuid),
        _ => Vec::new(),
    };
    Ok(Json(AreaOut {
        area_from: entry.area.as_ref().and(st.area_from(&id)),
        area_path,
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

/// Area `uuid` with every area above it in the pack, top first: East Bluff,
/// then 4. Flatiron. Empty when the pack doesn't have it.
pub(super) fn area_path(pack: &Pack, uuid: &str) -> Vec<folder::Tag> {
    let mut path = Vec::new();
    let mut cur = pack.areas.get(uuid);
    while let Some(a) = cur {
        // A loop in the pack's parents would never end.
        if path.len() > 64 || path.iter().any(|t: &folder::Tag| t.uuid == a.uuid) {
            break;
        }
        path.push(folder::Tag {
            uuid: a.uuid.clone(),
            name: a.name.clone(),
        });
        cur = a.parent_uuid.as_deref().and_then(|p| pack.areas.get(p));
    }
    path.reverse();
    path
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
        .map(|a| AreaChoice {
            uuid: a.uuid.clone(),
            name: a.name.clone(),
            path: area_path(pack, &a.uuid)
                .into_iter()
                .map(|t| t.name)
                .collect::<Vec<_>>()
                .join(" › "),
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.uuid.cmp(&b.uuid)));
    out
}

/// The areas this editor can put a photo in.
pub(super) async fn list_areas(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Json<Vec<AreaChoice>> {
    Json(match st.pack().as_deref() {
        Some(pack) => area_choices(pack, &crags(scope)),
        None => vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::pack::testing as pk;

    fn pack() -> (tempfile::TempDir, Pack) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pack.db");
        pk::write(&path);
        let pack = Pack::open(&path).unwrap();
        (dir, pack)
    }

    fn names(path: &[folder::Tag]) -> Vec<&str> {
        path.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn an_area_path_runs_from_the_top_down() {
        let (_dir, pack) = pack();
        assert_eq!(
            names(&area_path(&pack, pk::FLATIRON)),
            ["East Bluff", "4. Flatiron"]
        );
        assert_eq!(names(&area_path(&pack, pk::WEST_BLUFF)), ["West Bluff"]);
        assert_eq!(area_path(&pack, "not-in-the-pack"), []);
    }

    #[test]
    fn area_choices_name_each_area_with_the_ones_above_it() {
        let (_dir, pack) = pack();
        let paths: Vec<String> = area_choices(&pack, &Crags::All)
            .into_iter()
            .map(|c| c.path)
            .collect();
        assert!(
            paths.contains(&"East Bluff › 4. Flatiron".to_string()),
            "{paths:?}"
        );
        assert!(paths.contains(&"West Bluff".to_string()), "{paths:?}");
    }
}
