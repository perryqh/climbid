//! Offline identify (issue 167): the crags a phone may download, and each crag's
//! bundle ([`climbid_engine_matcher::offline`]).
//!
//! - `GET /web/offline/crags`: the crags with reference photos, each with its
//!   bundle's version, reference count and size.
//! - `GET /web/offline/crags/{uuid}`: that crag's bundle. Its `ETag` is the
//!   version; a phone that already has it gets `304` (which costs no download
//!   from its allowance).
//!
//! Who may download is `serve --offline-identify` (off, super admins or every
//! signed-in account), and only on a build that serves the browser module that
//! reads bundles. Downloads are rate-limited per account.
//!
//! A crag is the parent area of its walls, as the coverage page groups them.
//! A reference photo belongs to the crag of its wall (the desk's area for the
//! photo, else the one in its sidecar) and to the crag of each climb drawn on
//! it. Bundles name references by opaque ids, never photo names, and hold no
//! photo, no held-out photo, no line notes or markers.

use crate::serve::{ApiError, Server};
use crate::web::{web, web_user};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use climbid_engine_matcher::identify::Reference;
use climbid_engine_matcher::offline::{ClimbFacts, FORMAT, Header, encode};
use climbid_engine_topo::pack::Pack;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

/// Downloads one account may make in a day, after a burst of [`BURST`].
pub const PER_DAY: u32 = 40;
pub const BURST: u32 = 10;

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/web/offline/crags", get(list))
        .route("/web/offline/crags/{uuid}", get(download))
}

#[derive(Serialize, Debug)]
pub struct CragOut {
    pub crag_uuid: String,
    pub name: String,
    pub version: String,
    pub references: usize,
    pub bytes: usize,
    /// Where its walls are, on average, so the page can say how far away it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lng: Option<f64>,
}

#[derive(Serialize, Debug)]
pub struct ListOut {
    pub crags: Vec<CragOut>,
}

/// One crag's bundle, built.
pub struct Built {
    pub version: String,
    pub bytes: Vec<u8>,
    pub references: usize,
}

/// The crag of `area`: its parent when climbs sit on it directly (it's a wall),
/// else the area itself.
fn crag_of<'a>(pack: &'a Pack, walls: &HashSet<&str>, area: &'a str) -> &'a str {
    if walls.contains(area) {
        pack.parent_or_self(area)
    } else {
        area
    }
}

/// Which references belong to which crag, by index into `references`, each
/// crag's in photo-id order (so ties in the matcher fall as on the server).
pub fn crags_of(
    pack: &Pack,
    desk_areas: &BTreeMap<String, Option<String>>,
    references: &[Reference],
    deleted: &[String],
) -> BTreeMap<String, Vec<usize>> {
    let walls: HashSet<&str> = pack.climbs.values().map(|c| c.area_uuid.as_str()).collect();
    let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, r) in references.iter().enumerate() {
        if deleted.contains(&r.id) {
            continue;
        }
        let area = match desk_areas.get(&r.id) {
            Some(a) => a.as_deref(),
            None => r.sidecar.photo.area_uuid.as_deref(),
        };
        let mut mine: Vec<&str> = Vec::new();
        if let Some(a) = area.filter(|a| pack.areas.contains_key(*a)) {
            mine.push(crag_of(pack, &walls, a));
        }
        for l in &r.sidecar.lines {
            if let Some(c) = pack.climbs.get(&l.climb_uuid) {
                mine.push(crag_of(pack, &walls, &c.area_uuid));
            }
        }
        mine.sort_unstable();
        mine.dedup();
        for c in mine.into_iter().filter(|c| pack.areas.contains_key(*c)) {
            out.entry(c.to_string()).or_default().push(i);
        }
    }
    for v in out.values_mut() {
        v.sort_by(|&a, &b| references[a].id.cmp(&references[b].id));
    }
    out
}

/// Builds `crag`'s bundle from `refs` (indexes into `references`).
pub fn build(
    st: &Server,
    pack: &Pack,
    crag: &str,
    references: &[Reference],
    refs: &[usize],
    built_at: &str,
) -> Built {
    let named: Vec<(String, &Reference)> = refs
        .iter()
        .enumerate()
        .map(|(n, &i)| (format!("{crag}/{n:04}"), &references[i]))
        .collect();
    let mut areas = BTreeMap::new();
    let mut climbs = BTreeMap::new();
    for (_, r) in &named {
        if let Some(a) = &r.sidecar.photo.area_uuid
            && let Some(area) = pack.areas.get(a)
        {
            areas.insert(a.clone(), area.name.clone());
        }
        for l in &r.sidecar.lines {
            climbs
                .entry(l.climb_uuid.clone())
                .or_insert_with(|| ClimbFacts {
                    grade: pack.climbs.get(&l.climb_uuid).and_then(|c| c.grade.clone()),
                    mountain_project_url: pack.climb_url(&l.climb_uuid),
                });
        }
    }
    let header = |version: String, built_at: String| Header {
        format: FORMAT.to_string(),
        crag_uuid: crag.to_string(),
        crag_name: pack
            .areas
            .get(crag)
            .map_or_else(|| crag.to_string(), |a| a.name.clone()),
        version,
        built_at,
        radius_m: st.radius_m,
        params: st.params.clone(),
        references: vec![],
        areas: areas.clone(),
        climbs: climbs.clone(),
    };
    // The version is a hash of the bundle as it would be with no version and no
    // build time: it changes exactly when something the phone reads does.
    let plain = encode(header(String::new(), String::new()), &named);
    let version = Sha256::digest(&plain)
        .iter()
        .take(8)
        .fold(String::new(), |mut v, b| {
            let _ = write!(v, "{b:02x}");
            v
        });
    let bytes = encode(header(version.clone(), built_at.to_string()), &named);
    Built {
        version,
        bytes,
        references: named.len(),
    }
}

/// Every crag's bundle, built from the live index. Blocking. Empty without a
/// desk and its pack.
pub fn build_all(
    st: &Server,
    only: Option<&str>,
) -> Vec<(String, String, Built, Option<[f64; 2]>)> {
    let Some(desk) = st.desk.as_ref() else {
        return vec![];
    };
    let Some(pack) = desk.pack() else {
        return vec![];
    };
    let desk_areas: BTreeMap<String, Option<String>> = desk.photo_areas().into_iter().collect();
    let deleted = st.changes.deleted();
    let index = st
        .index
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let built_at = climbid_engine_topo::folder::now_rfc3339();
    crags_of(&pack, &desk_areas, &index.references, &deleted)
        .into_iter()
        .filter(|(c, _)| only.is_none_or(|o| o == c))
        .map(|(crag, refs)| {
            let b = build(st, &pack, &crag, &index.references, &refs, &built_at);
            let name = pack
                .areas
                .get(&crag)
                .map_or_else(|| crag.clone(), |a| a.name.clone());
            let at = centre(&pack, &crag);
            (crag, name, b, at)
        })
        .collect()
}

/// The mean position of the walls under `crag`, else the crag's own (a wall
/// that is its own crag), when the pack has one.
fn centre(pack: &Pack, crag: &str) -> Option<[f64; 2]> {
    let pts: Vec<[f64; 2]> = pack
        .areas
        .values()
        .filter(|a| a.uuid != crag && pack.area_within(&a.uuid, crag))
        .filter_map(|a| Some([a.lat?, a.lng?]))
        .collect();
    if pts.is_empty() {
        let a = pack.areas.get(crag)?;
        return Some([a.lat?, a.lng?]);
    }
    {
        let n = pts.len() as f64;
        Some([
            pts.iter().map(|p| p[0]).sum::<f64>() / n,
            pts.iter().map(|p| p[1]).sum::<f64>() / n,
        ])
    }
}

/// The signed-in account, when it may download crags.
fn allowed(
    st: &Server,
    headers: &HeaderMap,
) -> Result<climbid_engine_store::accounts::Who, ApiError> {
    let who = web_user(st, headers, false)?;
    if st.offline_identify_for(who.role) {
        Ok(who)
    } else {
        Err(ApiError::forbidden(
            "offline identify isn't turned on for this account",
        ))
    }
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    r
}

async fn list(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(crate::web::not_found());
    }
    allowed(&st, &headers)?;
    let st2 = st.clone();
    let built = tokio::task::spawn_blocking(move || build_all(&st2, None))
        .await
        .map_err(ApiError::internal)?;
    let crags = built
        .into_iter()
        .map(|(crag_uuid, name, b, at)| CragOut {
            crag_uuid,
            name,
            version: b.version,
            references: b.references,
            bytes: b.bytes.len(),
            lat: at.map(|p| p[0]),
            lng: at.map(|p| p[1]),
        })
        .collect();
    Ok(private(Json(ListOut { crags }).into_response()))
}

async fn download(
    State(st): State<Arc<Server>>,
    Path(uuid): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(crate::web::not_found());
    }
    let who = allowed(&st, &headers)?;
    let st2 = st.clone();
    let wanted = uuid.clone();
    let mut built = tokio::task::spawn_blocking(move || build_all(&st2, Some(&wanted)))
        .await
        .map_err(ApiError::internal)?;
    let Some((_, _, b, _)) = built.pop() else {
        return Err(ApiError::not_found(format!(
            "no crag {uuid} with reference photos"
        )));
    };
    let etag = format!("\"{}\"", b.version);
    let have = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
    if have {
        let mut r = private(StatusCode::NOT_MODIFIED.into_response());
        r.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&etag).map_err(ApiError::internal)?,
        );
        return Ok(r);
    }
    st.offline_limit
        .take(who.id.0, Instant::now())
        .map_err(ApiError::rate_limited)?;
    eprintln!(
        "offline: crag {uuid} ({} references, {} KB) for account {}",
        b.references,
        b.bytes.len() / 1024,
        who.id
    );
    let mut r = private(b.bytes.into_response());
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(ApiError::internal)?,
    );
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_matcher::matcher::Extracted;
    use climbid_engine_topo::format::Sidecar;
    use climbid_engine_topo::pack::testing::*;

    fn pack() -> Pack {
        Pack::from_connection(&connection()).unwrap()
    }

    /// A reference with no features, tagged `area`, with a line on each of `climbs`.
    fn reference(id: &str, area: Option<&str>, climbs: &[&str]) -> Reference {
        let lines: Vec<serde_json::Value> = climbs
            .iter()
            .map(|c| serde_json::json!({"climb_uuid": c, "climb_name": "x", "points": [[0.1, 0.9], [0.2, 0.1]]}))
            .collect();
        let sidecar: Sidecar = serde_json::from_value(serde_json::json!({
            "schema": "climbid-engine/topo@1",
            "photo": {"id": id, "width": 4, "height": 3, "area_uuid": area},
            "lines": lines,
            "updated_at": "2026-12-11T00:00:00Z"
        }))
        .unwrap();
        Reference {
            id: id.to_string(),
            sidecar,
            features: Extracted::from_features(4, 3, &[]),
            scaled: vec![],
        }
    }

    fn ids(refs: &[Reference], v: &[usize]) -> Vec<String> {
        v.iter().map(|&i| refs[i].id.clone()).collect()
    }

    #[test]
    fn a_reference_goes_with_the_crag_of_its_wall() {
        let refs = [
            reference("b-flat", Some(FLATIRON), &[]),
            reference("a-ped", Some(PEDESTAL), &[]),
            reference("west", Some(WEST_BLUFF), &[]),
        ];
        let got = crags_of(&pack(), &BTreeMap::new(), &refs, &[]);
        assert_eq!(got.keys().collect::<Vec<_>>(), [PARK, WEST_BLUFF]);
        // In photo-id order, as the server breaks ties.
        assert_eq!(ids(&refs, &got[PARK]), ["a-ped", "b-flat"]);
        assert_eq!(ids(&refs, &got[WEST_BLUFF]), ["west"]);
    }

    #[test]
    fn the_desks_area_beats_the_sidecars_even_when_it_is_none() {
        let refs = [
            reference("moved", Some(FLATIRON), &[]),
            reference("cleared", Some(FLATIRON), &[]),
        ];
        let desk = BTreeMap::from([
            ("moved".to_string(), Some(WEST_BLUFF.to_string())),
            ("cleared".to_string(), None),
        ]);
        let got = crags_of(&pack(), &desk, &refs, &[]);
        assert_eq!(got.keys().collect::<Vec<_>>(), [WEST_BLUFF]);
        assert_eq!(ids(&refs, &got[WEST_BLUFF]), ["moved"]);
    }

    #[test]
    fn a_reference_also_goes_with_the_crags_of_the_climbs_drawn_on_it() {
        let refs = [
            reference("untagged", None, &[WEST_CLIMB]),
            reference("both", Some(FLATIRON), &[WEST_CLIMB, BIG_FLAT_IRON]),
        ];
        let got = crags_of(&pack(), &BTreeMap::new(), &refs, &[]);
        assert_eq!(ids(&refs, &got[PARK]), ["both"]);
        assert_eq!(ids(&refs, &got[WEST_BLUFF]), ["both", "untagged"]);
    }

    #[test]
    fn deleted_and_unplaced_references_go_nowhere() {
        let refs = [
            reference("gone", Some(FLATIRON), &[]),
            reference("nowhere", None, &["local:new-climb"]),
            reference("stranger", Some("not-in-the-pack"), &[]),
        ];
        let got = crags_of(&pack(), &BTreeMap::new(), &refs, &["gone".to_string()]);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_crag_sits_at_the_middle_of_its_walls() {
        let p = pack();
        let [lat, lng] = centre(&p, PARK).unwrap();
        // Flatiron, Pedestal, Far Wall and Empty Wall.
        let want_lat = (43.41363 + 43.41372 + 43.4170 + 43.41364) / 4.0;
        let want_lng = (-89.71238 - 89.71205 - 89.7050 - 89.71239) / 4.0;
        assert!((lat - want_lat).abs() < 1e-9 && (lng - want_lng).abs() < 1e-9);
        // A wall that is its own crag sits where it is.
        assert_eq!(centre(&p, WEST_BLUFF), Some([43.42, -89.74]));
        assert_eq!(centre(&p, "not-in-the-pack"), None);
    }
}
