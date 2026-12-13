//! The coverage map at `/coverage`: which walls have reference photos with
//! lines (identify can answer there), which have photos but no lines yet, and
//! which have nothing. A `no_coverage` answer on the identify page links here.
//!
//! - `GET /web/coverage` (anyone signed in): the walls of every crag that has
//!   at least one reference photo, each with its status and counts. A crag
//!   admin also gets the walls of their own crags, and for walls they can edit,
//!   the climbs that still have no line ("what to photograph next"). Super
//!   admins also get the number of photos with no wall.
//! - The help-draw queue (crag admins and super admins): climbs with no line
//!   that already have a desk photo to draw them on, each linking to the desk
//!   open on that photo with the climb picked. Regular users get a link to ask
//!   to become a crag admin instead: drawing stays with crag admins, since
//!   `ClimbID` is not a community site (docs/GOALS.md).
//!
//! This is not a map for planning a day out (see docs/GOALS.md): it lists only
//! crags `ClimbID` already has photos for, and shows walls as dots on a plain
//! plot with no basemap. Where the climber stood (from the identify link) never
//! reaches the server: the page reads it from the URL fragment and measures
//! distances in the browser.

use crate::desk::Drawable;
use crate::serve::{ApiError, Server};
use crate::web::{asset, not_found, page, web, web_user};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use climbid_engine_store::accounts::{Crags, Who};
use climbid_engine_topo::pack::{Climb, Pack, sort_left_to_right};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

pub(crate) const COVERAGE_HTML: &str = include_str!("../web/app/coverage.html");
const COVERAGE_JS: &str = include_str!("../web/app/coverage.js");

/// The most walls one answer lists, covered walls first.
pub const MAX_WALLS: usize = 500;
/// The most climbs the help-draw queue lists.
pub const MAX_HELP: usize = 50;

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/coverage", get(|s| page(s, COVERAGE_HTML)))
        .route(
            "/web/coverage.js",
            get(|s| asset(s, "text/javascript", COVERAGE_JS)),
        )
        .route("/web/coverage", get(coverage))
}

/// How well identify knows a wall.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// A reference photo with lines shows it: identify can answer here.
    Lines,
    /// Photos, but no lines drawn yet: identify can't answer yet.
    Photos,
    /// Nothing yet.
    None,
}

/// A reference photo identify matches against: its id, its area, and the
/// climbs drawn on it.
#[derive(Debug, Clone)]
pub struct Reference {
    pub id: String,
    pub area: Option<String>,
    pub climbs: Vec<String>,
    /// Of `climbs`, the boulder problems marked only "roughly here" on this
    /// photo: a hollow pin whose start nobody has confirmed at the boulder.
    pub rough: Vec<String>,
}

impl Reference {
    /// Photo `id` with its sidecar. Only drawn lines count: a start only (one
    /// point, tapped at the crag) isn't a line identify can show yet.
    pub fn of(id: &str, sidecar: &climbid_engine_topo::format::Sidecar) -> Self {
        let drawn = || sidecar.lines.iter().filter(|l| l.is_drawn());
        Self {
            id: id.to_string(),
            area: sidecar.photo.area_uuid.clone(),
            climbs: drawn().map(|l| l.climb_uuid.clone()).collect(),
            rough: drawn()
                .filter(|l| l.approximate)
                .map(|l| l.climb_uuid.clone())
                .collect(),
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct MissingClimb {
    pub uuid: String,
    pub name: String,
    pub grade: Option<String>,
    /// The desk photo to draw it on, when there is one (see [`help_queue`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
    /// Why that photo: Field Mode tells "on a photo, draw it at the desk"
    /// (`start`, `tagged`) from "photograph it" (`wall`, or no photo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<Why>,
}

/// Why a photo was picked to draw a climb on, best first.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Its start was tapped on this photo at the crag: draw up from the dot.
    Start,
    /// Tagged on this photo at the crag.
    Tagged,
    /// A photo of its wall.
    Wall,
}

/// One climb in the help-draw queue: no line yet, and a desk photo to draw it on.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct HelpItem {
    pub climb_uuid: String,
    pub name: String,
    pub grade: Option<String>,
    pub wall_uuid: String,
    pub wall: String,
    pub photo: String,
    pub why: Why,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Wall {
    pub uuid: String,
    pub name: String,
    /// The crag it belongs to (its parent area), for grouping.
    pub crag_uuid: String,
    pub crag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lng: Option<f64>,
    pub status: Status,
    /// Photos on the desk placed on this wall, with or without lines.
    pub photos: usize,
    /// Of those, the ones identify matches against (with lines).
    pub references: usize,
    /// Climbs `OpenBeta` lists on this wall.
    pub climbs: usize,
    /// Of those, the ones with a line on some reference photo.
    pub climbs_with_lines: usize,
    /// The signed-in user can add photos and draw lines here.
    pub editable: bool,
    /// Climbs with no line yet, left to right. Only on walls the user can edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<Vec<MissingClimb>>,
    /// Boulder problems marked only "roughly here" (hollow pins), left to
    /// right: they count as covered, but their start wants checking at the
    /// boulder. Only on walls the user can edit, and left out when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rough: Option<Vec<String>>,
    /// Each climb's Mountain Project page, by climb uuid, where the pack knows
    /// it: Field Mode links every climb in its to-do list. Only on walls the
    /// user can edit, and left out when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub climb_urls: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mountain_project_url: Option<String>,
}

#[derive(Serialize, Debug, PartialEq, Default)]
pub struct Totals {
    pub lines: usize,
    pub photos: usize,
    pub none: usize,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct CoverageOut {
    /// False when the server has no pack, so walls can't be named.
    pub has_pack: bool,
    /// Covered walls first, then by crag and name.
    pub walls: Vec<Wall>,
    pub totals: Totals,
    /// Walls left off past [`MAX_WALLS`].
    pub more: usize,
    /// Desk photos with no wall yet: super admins only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unplaced: Option<usize>,
    /// Climbs with no line that have a photo to draw them on, best first:
    /// crag admins and super admins only (see [`help_queue`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help_draw: Option<Vec<HelpItem>>,
}

/// Who is asking, as far as coverage cares.
pub struct Viewer {
    /// Where they can edit; None for regular users.
    pub crags: Option<Crags>,
    pub super_admin: bool,
}

impl Viewer {
    pub fn of(w: &Who) -> Self {
        Self {
            crags: w.crags(),
            super_admin: w.is_super_admin(),
        }
    }
}

/// Works out each wall's coverage.
///
/// - `photos`: every desk photo with its area.
/// - `references`: the live index: photos with lines.
///
/// A wall is an area `OpenBeta` lists climbs on directly. The walls listed are
/// those of every crag (a wall's parent) holding a photo, a reference, or a
/// climb drawn on one, plus a crag admin's own crags.
pub fn compute(
    pack: &Pack,
    photos: &[(String, Option<String>)],
    references: &[Reference],
    viewer: &Viewer,
) -> CoverageOut {
    // Climbs directly on each area: the areas in here are the walls.
    let mut direct: HashMap<&str, Vec<&Climb>> = HashMap::new();
    for c in pack.climbs.values() {
        direct.entry(c.area_uuid.as_str()).or_default().push(c);
    }
    let in_pack = |a: &str| pack.areas.contains_key(a);
    let group_of = |a: &str| -> String {
        if direct.contains_key(a) {
            pack.parent_or_self(a).to_string()
        } else {
            a.to_string()
        }
    };

    // The desk's area for a photo beats the one saved in its sidecar.
    let desk_area: HashMap<&str, Option<&str>> = photos
        .iter()
        .map(|(id, a)| (id.as_str(), a.as_deref()))
        .collect();
    let mut photos_on: HashMap<&str, usize> = HashMap::new();
    let mut unplaced = 0;
    for (_, a) in photos {
        match a.as_deref().filter(|a| in_pack(a)) {
            Some(a) => *photos_on.entry(a).or_default() += 1,
            None => unplaced += 1,
        }
    }
    let mut refs_on: HashMap<&str, usize> = HashMap::new();
    let mut drawn: HashSet<&str> = HashSet::new();
    // Climbs with a mark on some photo that isn't "roughly here".
    let mut firm: HashSet<&str> = HashSet::new();
    let mut groups: BTreeSet<String> = BTreeSet::new();
    for r in references {
        let area = match desk_area.get(r.id.as_str()) {
            Some(a) => *a,
            None => r.area.as_deref(),
        };
        if let Some(a) = area.filter(|a| in_pack(a)) {
            *refs_on.entry(a).or_default() += 1;
            groups.insert(group_of(a));
        }
        for c in &r.climbs {
            if let Some(climb) = pack.climbs.get(c) {
                drawn.insert(climb.uuid.as_str());
                if !r.rough.contains(c) {
                    firm.insert(climb.uuid.as_str());
                }
                groups.insert(group_of(&climb.area_uuid));
            }
        }
    }
    for a in photos_on.keys() {
        groups.insert(group_of(a));
    }
    if let Some(Crags::Within(mine)) = &viewer.crags {
        for a in mine.iter().filter(|a| in_pack(a)) {
            groups.insert(group_of(a));
        }
    }

    let listed = |w: &str| {
        groups.contains(&group_of(w))
            || groups
                .iter()
                .any(|g| !direct.contains_key(g.as_str()) && pack.area_within(w, g))
    };
    let mut walls: Vec<Wall> = direct
        .iter()
        .filter(|(w, _)| in_pack(w) && listed(w))
        .map(|(w, climbs)| {
            let area = &pack.areas[*w];
            let crag_uuid = pack.parent_or_self(w).to_string();
            let crag = pack
                .areas
                .get(&crag_uuid)
                .map_or_else(|| area.name.clone(), |a| a.name.clone());
            let with_lines = climbs
                .iter()
                .filter(|c| drawn.contains(c.uuid.as_str()))
                .count();
            let photos = photos_on.get(*w).copied().unwrap_or(0);
            let references = refs_on.get(*w).copied().unwrap_or(0);
            let status = if references > 0 || with_lines > 0 {
                Status::Lines
            } else if photos > 0 {
                Status::Photos
            } else {
                Status::None
            };
            let editable = viewer
                .crags
                .as_ref()
                .is_some_and(|c| c.allows(Some(pack), Some(w)));
            let left_to_right = |keep: &dyn Fn(&str) -> bool| {
                let mut v: Vec<&Climb> = climbs.iter().copied().filter(|c| keep(&c.uuid)).collect();
                sort_left_to_right(&mut v);
                v
            };
            let missing = editable.then(|| {
                left_to_right(&|c| !drawn.contains(c))
                    .into_iter()
                    .map(|c| MissingClimb {
                        uuid: c.uuid.clone(),
                        name: c.name.clone(),
                        grade: c.grade.clone(),
                        photo: None,
                        why: None,
                    })
                    .collect()
            });
            let rough = editable
                .then(|| {
                    left_to_right(&|c| drawn.contains(c) && !firm.contains(c))
                        .into_iter()
                        .map(|c| c.uuid.clone())
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty());
            let climb_urls = editable
                .then(|| {
                    climbs
                        .iter()
                        .filter_map(|c| Some((c.uuid.clone(), pack.climb_url(&c.uuid)?)))
                        .collect::<BTreeMap<_, _>>()
                })
                .filter(|m| !m.is_empty());
            Wall {
                uuid: area.uuid.clone(),
                name: area.name.clone(),
                crag_uuid,
                crag,
                lat: area.lat,
                lng: area.lng,
                status,
                photos,
                references,
                climbs: climbs.len(),
                climbs_with_lines: with_lines,
                editable,
                missing,
                rough,
                climb_urls,
                mountain_project_url: pack.area_url(w),
            }
        })
        .collect();
    walls.sort_by(|a, b| {
        a.status
            .cmp(&b.status)
            .then_with(|| a.crag.cmp(&b.crag))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.uuid.cmp(&b.uuid))
    });
    let mut totals = Totals::default();
    for w in &walls {
        match w.status {
            Status::Lines => totals.lines += 1,
            Status::Photos => totals.photos += 1,
            Status::None => totals.none += 1,
        }
    }
    let more = walls.len().saturating_sub(MAX_WALLS);
    walls.truncate(MAX_WALLS);
    CoverageOut {
        has_pack: true,
        walls,
        totals,
        more,
        unplaced: viewer.super_admin.then_some(unplaced),
        help_draw: None,
    }
}

/// The help-draw queue: for every climb still missing a line on a wall the
/// viewer can edit, the desk photo to draw it on, set on the climb in
/// `walls`. Best photo first: one where its start was tapped at the crag,
/// then one it was tagged on, then the newest photo of its wall. A climb
/// with no photo at all stays off the queue (it needs photos first). The
/// queue lists climbs with a photo, best reason first, then wall by wall
/// (in `walls` order) and left to right, up to [`MAX_HELP`].
///
/// `photos` are the desk photos the viewer can edit. Crag admins only: this
/// is how they share out drawing, not something regular users see (`ClimbID`
/// is not a community site; see docs/GOALS.md).
pub fn help_queue(walls: &mut [Wall], photos: &[Drawable]) -> Vec<HelpItem> {
    let mut newest: Vec<&Drawable> = photos.iter().collect();
    newest.sort_by(|a, b| {
        b.captured_at
            .cmp(&a.captured_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut out = Vec::new();
    for w in walls.iter_mut() {
        let Some(missing) = w.missing.as_mut() else {
            continue;
        };
        for c in missing.iter_mut() {
            let free = |p: &&&Drawable| !p.drawn.contains(&c.uuid);
            let pick = newest
                .iter()
                .filter(free)
                .find(|p| p.starts.contains(&c.uuid))
                .map(|p| (p, Why::Start))
                .or_else(|| {
                    newest
                        .iter()
                        .filter(free)
                        .find(|p| p.tagged.contains(&c.uuid))
                        .map(|p| (p, Why::Tagged))
                })
                .or_else(|| {
                    newest
                        .iter()
                        .filter(free)
                        .find(|p| p.area.as_deref() == Some(w.uuid.as_str()))
                        .map(|p| (p, Why::Wall))
                });
            let Some((p, why)) = pick else { continue };
            c.photo = Some(p.id.clone());
            c.why = Some(why);
            out.push(HelpItem {
                climb_uuid: c.uuid.clone(),
                name: c.name.clone(),
                grade: c.grade.clone(),
                wall_uuid: w.uuid.clone(),
                wall: w.name.clone(),
                photo: p.id.clone(),
                why,
            });
        }
    }
    // Stable: keeps wall order and left to right within each reason.
    out.sort_by_key(|h| h.why);
    out.truncate(MAX_HELP);
    out
}

/// The coverage `viewer` sees on this server: every wall from [`compute`], and
/// for crag admins and super admins the help-draw queue. Blocking: reads the
/// desk and the live index. The page's answer, and the operator's MCP server's.
pub fn for_viewer(st: &Server, viewer: &Viewer) -> CoverageOut {
    let empty = || CoverageOut {
        has_pack: false,
        walls: vec![],
        totals: Totals::default(),
        more: 0,
        unplaced: None,
        help_draw: None,
    };
    let Some(desk) = st.desk.as_ref() else {
        return empty();
    };
    let Some(pack) = desk.pack() else {
        return empty();
    };
    let photos = desk.photo_areas();
    let references: Vec<Reference> = {
        let ix = st
            .index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ix.references
            .iter()
            .map(|r| Reference::of(&r.id, &r.sidecar))
            .collect()
    };
    let mut out = compute(&pack, &photos, &references, viewer);
    if let Some(crags) = &viewer.crags {
        out.help_draw = Some(help_queue(&mut out.walls, &desk.drawables(crags)));
    }
    out
}

async fn coverage(State(st): State<Arc<Server>>, headers: HeaderMap) -> Result<Response, ApiError> {
    if web(&st).is_none() {
        return Ok(not_found());
    }
    let who = web_user(&st, &headers, false)?;
    let viewer = Viewer::of(&who);
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || for_viewer(&st2, &viewer))
        .await
        .map_err(ApiError::internal)?;
    let mut r = Json(out).into_response();
    // Changes with every desk save; private to the signed-in browser.
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::pack::testing::{
        BIG_FLAT_IRON, EMPTY_WALL, FAR_CLIMB, FAR_WALL, FLATIRON, PARK, PEDESTAL, PEDESTAL_CLIMB,
        THE_FLATIRON, WEST_BLUFF, connection,
    };

    fn reference(id: &str, area: Option<&str>, climbs: &[&str]) -> Reference {
        Reference {
            id: id.into(),
            area: area.map(str::to_string),
            climbs: climbs
                .iter()
                .map(std::string::ToString::to_string)
                .collect(),
            rough: vec![],
        }
    }

    fn pack() -> Pack {
        Pack::from_connection(&connection()).unwrap()
    }

    fn regular() -> Viewer {
        Viewer {
            crags: None,
            super_admin: false,
        }
    }

    fn super_admin() -> Viewer {
        Viewer {
            crags: Some(Crags::All),
            super_admin: true,
        }
    }

    fn crag_admin(areas: &[&str]) -> Viewer {
        Viewer {
            crags: Some(Crags::Within(
                areas.iter().map(std::string::ToString::to_string).collect(),
            )),
            super_admin: false,
        }
    }

    fn photo(id: &str, area: Option<&str>) -> (String, Option<String>) {
        (id.into(), area.map(str::to_string))
    }

    #[test]
    fn a_start_only_line_is_not_coverage() {
        use climbid_engine_topo::format::{Line, Photo, Role, Sidecar};
        let mut sc = Sidecar::new(
            Photo {
                id: "flat_1".into(),
                sha256: None,
                width: 30,
                height: 40,
                captured_at: None,
                gps: None,
                area_uuid: Some(FLATIRON.into()),
                role: Role::Reference,
                boulder: false,
            },
            "2026-12-08T00:00:00Z".into(),
        );
        let mut drawn = Line::start_only(BIG_FLAT_IRON, "Big Flat Iron", [0.4, 0.9]);
        drawn.points.push([0.45, 0.3]);
        sc.lines.push(drawn);
        sc.lines
            .push(Line::start_only(THE_FLATIRON, "The Flatiron", [0.6, 0.9]));
        let r = Reference::of("flat_1", &sc);
        assert_eq!(r.climbs, [BIG_FLAT_IRON]);
        let out = compute(
            &pack(),
            &[photo("flat_1", Some(FLATIRON))],
            &[r],
            &crag_admin(&[PARK]),
        );
        let flat = wall(&out, FLATIRON);
        assert_eq!(flat.climbs_with_lines, 1);
        let missing: Vec<_> = flat
            .missing
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.uuid.as_str())
            .collect();
        assert!(missing.contains(&THE_FLATIRON), "{missing:?}");
    }

    fn sidecar_on(id: &str, area: &str) -> climbid_engine_topo::format::Sidecar {
        use climbid_engine_topo::format::{Photo, Role, Sidecar};
        Sidecar::new(
            Photo {
                id: id.into(),
                sha256: None,
                width: 30,
                height: 40,
                captured_at: None,
                gps: None,
                area_uuid: Some(area.into()),
                role: Role::Reference,
                boulder: true,
            },
            "2026-12-13T00:00:00Z".into(),
        )
    }

    #[test]
    fn a_rough_pin_is_covered_but_listed_to_check() {
        use climbid_engine_topo::format::Line;
        let mut sc = sidecar_on("egg_1", FLATIRON);
        let mut rough = Line::pin(THE_FLATIRON, "The Flatiron", [0.6, 0.9]);
        rough.approximate = true;
        sc.lines.push(rough);
        sc.lines
            .push(Line::pin(BIG_FLAT_IRON, "Big Flat Iron", [0.3, 0.9]));
        let r = Reference::of("egg_1", &sc);
        assert_eq!(r.climbs, [THE_FLATIRON, BIG_FLAT_IRON]);
        assert_eq!(r.rough, [THE_FLATIRON]);

        let photos = [photo("egg_1", Some(FLATIRON))];
        let out = compute(
            &pack(),
            &photos,
            std::slice::from_ref(&r),
            &crag_admin(&[PARK]),
        );
        let flat = wall(&out, FLATIRON);
        // Both pins count: identify can show them.
        assert_eq!(flat.climbs_with_lines, 2);
        assert_eq!(flat.missing.as_ref().unwrap().as_slice(), []);
        assert_eq!(flat.rough.as_deref(), Some(&[THE_FLATIRON.to_string()][..]));

        // Regular users see status only, never what to check.
        let out = compute(&pack(), &photos, std::slice::from_ref(&r), &regular());
        assert_eq!(wall(&out, FLATIRON).rough, None);
    }

    #[test]
    fn editable_walls_link_each_climb_to_mountain_project() {
        let mut p = pack();
        p.mountain_project
            .insert(BIG_FLAT_IRON.into(), "105732012".into());
        p.mountain_project
            .insert(PEDESTAL_CLIMB.into(), "105732013".into());
        let photos = [photo("f", Some(FLATIRON)), photo("ped", Some(PEDESTAL))];
        let out = compute(&p, &photos, &[], &crag_admin(&[FLATIRON]));
        let urls = wall(&out, FLATIRON).climb_urls.as_ref().unwrap();
        assert_eq!(
            urls.get(BIG_FLAT_IRON).map(String::as_str),
            Some("https://www.mountainproject.com/route/105732012")
        );
        assert_eq!(urls.len(), 1, "climbs with no id are left out: {urls:?}");
        // Not theirs to edit: left out.
        assert_eq!(wall(&out, PEDESTAL).climb_urls, None);
        let out = compute(&p, &photos, &[], &regular());
        assert_eq!(wall(&out, FLATIRON).climb_urls, None);
    }

    #[test]
    fn a_firm_mark_on_any_photo_clears_the_rough_one() {
        use climbid_engine_topo::format::Line;
        let mut first = sidecar_on("egg_1", FLATIRON);
        let mut rough = Line::pin(THE_FLATIRON, "The Flatiron", [0.6, 0.9]);
        rough.approximate = true;
        first.lines.push(rough);
        let mut second = sidecar_on("egg_2", FLATIRON);
        second
            .lines
            .push(Line::pin(THE_FLATIRON, "The Flatiron", [0.5, 0.8]));
        let refs = [
            Reference::of("egg_1", &first),
            Reference::of("egg_2", &second),
        ];
        let out = compute(
            &pack(),
            &[
                photo("egg_1", Some(FLATIRON)),
                photo("egg_2", Some(FLATIRON)),
            ],
            &refs,
            &crag_admin(&[PARK]),
        );
        let flat = wall(&out, FLATIRON);
        assert_eq!(flat.rough, None, "left out when none");
        assert_eq!(flat.climbs_with_lines, 1);
    }

    fn wall<'a>(out: &'a CoverageOut, uuid: &str) -> &'a Wall {
        out.walls
            .iter()
            .find(|w| w.uuid == uuid)
            .unwrap_or_else(|| panic!("{uuid} not listed: {:?}", out.walls))
    }

    #[test]
    fn nothing_on_the_desk_lists_nothing() {
        let out = compute(&pack(), &[], &[], &regular());
        assert!(out.walls.is_empty(), "{:?}", out.walls);
        assert_eq!(out.totals, Totals::default());
        assert_eq!(out.unplaced, None, "only super admins see unplaced photos");
    }

    #[test]
    fn walls_get_lines_photos_or_nothing() {
        let p = pack();
        let photos = [
            photo("flat-1", Some(FLATIRON)),
            photo("flat-2", Some(FLATIRON)),
            photo("ped-1", Some(PEDESTAL)),
        ];
        let refs = [reference("flat-1", Some(FLATIRON), &[BIG_FLAT_IRON])];
        let out = compute(&p, &photos, &refs, &regular());
        let flat = wall(&out, FLATIRON);
        assert_eq!(flat.status, Status::Lines);
        assert_eq!((flat.photos, flat.references), (2, 1));
        assert_eq!((flat.climbs, flat.climbs_with_lines), (2, 1));
        assert_eq!(flat.crag, "East Bluff");
        assert_eq!(flat.crag_uuid, PARK);
        let ped = wall(&out, PEDESTAL);
        assert_eq!(ped.status, Status::Photos);
        assert_eq!(
            (ped.photos, ped.references, ped.climbs_with_lines),
            (1, 0, 0)
        );
        // The rest of East Bluff shows, with nothing, so climbers know.
        assert_eq!(wall(&out, FAR_WALL).status, Status::None);
        // East Bluff's empty wall has no climbs, so it isn't a wall.
        assert!(!out.walls.iter().any(|w| w.uuid == EMPTY_WALL));
        // West Bluff has no photos: not listed at all.
        assert!(!out.walls.iter().any(|w| w.uuid == WEST_BLUFF));
        assert_eq!(
            out.totals,
            Totals {
                lines: 1,
                photos: 1,
                none: 1
            }
        );
        let order: Vec<_> = out.walls.iter().map(|w| w.status).collect();
        assert_eq!(
            order,
            vec![Status::Lines, Status::Photos, Status::None],
            "covered first"
        );
    }

    #[test]
    fn a_line_for_a_climb_on_another_wall_covers_that_wall_too() {
        let p = pack();
        // One photo of the Flatiron also shows the Pedestal's route.
        let photos = [photo("flat-1", Some(FLATIRON))];
        let refs = [reference("flat-1", Some(FLATIRON), &[PEDESTAL_CLIMB])];
        let out = compute(&p, &photos, &refs, &regular());
        let ped = wall(&out, PEDESTAL);
        assert_eq!(ped.status, Status::Lines);
        assert_eq!((ped.photos, ped.climbs_with_lines), (0, 1));
    }

    #[test]
    fn the_desk_area_beats_the_sidecar_and_local_climbs_are_ignored() {
        let p = pack();
        let photos = [photo("x", Some(PEDESTAL))];
        let refs = [reference("x", Some(FLATIRON), &["local:left-crack"])];
        let out = compute(&p, &photos, &refs, &regular());
        assert_eq!(wall(&out, PEDESTAL).references, 1);
        assert_eq!(wall(&out, FLATIRON).references, 0);
        assert_eq!(wall(&out, FLATIRON).status, Status::None);
        // A reference the desk doesn't know keeps its sidecar's area.
        let out = compute(&p, &[], &[reference("y", Some(FAR_WALL), &[])], &regular());
        assert_eq!(wall(&out, FAR_WALL).status, Status::Lines);
    }

    #[test]
    fn a_wall_with_no_parent_is_its_own_crag() {
        let p = pack();
        let photos = [photo("w", Some(WEST_BLUFF))];
        let out = compute(&p, &photos, &[], &regular());
        assert_eq!(out.walls.len(), 1, "{:?}", out.walls);
        assert_eq!(out.walls[0].crag, "West Bluff");
        assert_eq!(out.walls[0].status, Status::Photos);
    }

    #[test]
    fn a_photo_placed_on_a_crag_lists_that_crags_walls() {
        let p = pack();
        let out = compute(&p, &[photo("c", Some(PARK))], &[], &regular());
        let ids: HashSet<_> = out.walls.iter().map(|w| w.uuid.as_str()).collect();
        assert_eq!(ids, HashSet::from([FLATIRON, PEDESTAL, FAR_WALL]));
        assert!(out.walls.iter().all(|w| w.status == Status::None));
    }

    #[test]
    fn regular_users_see_status_but_not_whats_missing() {
        let p = pack();
        let photos = [photo("flat-1", Some(FLATIRON))];
        let refs = [reference("flat-1", Some(FLATIRON), &[BIG_FLAT_IRON])];
        let out = compute(&p, &photos, &refs, &regular());
        assert!(out.walls.iter().all(|w| !w.editable && w.missing.is_none()));
        let text = serde_json::to_string(&out).unwrap();
        assert!(!text.contains("missing"), "{text}");
        assert!(!text.contains("unplaced"), "{text}");
    }

    #[test]
    fn crag_admins_see_whats_missing_on_their_own_walls_only() {
        let p = pack();
        let photos = [
            photo("flat-1", Some(FLATIRON)),
            photo("ped", Some(PEDESTAL)),
        ];
        let refs = [reference("flat-1", Some(FLATIRON), &[BIG_FLAT_IRON])];
        let out = compute(&p, &photos, &refs, &crag_admin(&[FLATIRON]));
        let flat = wall(&out, FLATIRON);
        assert!(flat.editable);
        let missing: Vec<_> = flat
            .missing
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.uuid.as_str())
            .collect();
        assert_eq!(missing, vec![THE_FLATIRON], "Big Flat Iron has its line");
        let ped = wall(&out, PEDESTAL);
        assert!(!ped.editable && ped.missing.is_none(), "not their wall");
        assert_eq!(out.unplaced, None);
    }

    #[test]
    fn a_crag_admins_own_crag_shows_even_with_no_photos() {
        let p = pack();
        let out = compute(&p, &[], &[], &crag_admin(&[PARK]));
        let ids: HashSet<_> = out.walls.iter().map(|w| w.uuid.as_str()).collect();
        assert_eq!(ids, HashSet::from([FLATIRON, PEDESTAL, FAR_WALL]));
        let far = wall(&out, FAR_WALL);
        assert!(far.editable);
        let missing: Vec<_> = far
            .missing
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.uuid.as_str())
            .collect();
        assert_eq!(missing, vec![FAR_CLIMB]);
        // A regular user sees none of it.
        let left = compute(&p, &[], &[], &regular()).walls;
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn missing_climbs_go_left_to_right() {
        let p = pack();
        let out = compute(&p, &[photo("f", Some(FLATIRON))], &[], &super_admin());
        let names: Vec<_> = wall(&out, FLATIRON)
            .missing
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, vec!["The Flatiron", "Big Flat Iron"]);
    }

    #[test]
    fn super_admins_see_every_wall_editable_and_unplaced_photos() {
        let p = pack();
        let photos = [
            photo("f", Some(FLATIRON)),
            photo("lost", None),
            photo("odd", Some("00000000-0000-4000-8000-00000000ffff")),
        ];
        let out = compute(&p, &photos, &[], &super_admin());
        assert!(out.walls.iter().all(|w| w.editable && w.missing.is_some()));
        assert_eq!(
            out.unplaced,
            Some(2),
            "no area, and an area the pack doesn't know"
        );
    }

    #[test]
    fn walls_carry_where_they_are() {
        let p = pack();
        let out = compute(&p, &[photo("f", Some(FLATIRON))], &[], &regular());
        let f = wall(&out, FLATIRON);
        assert_eq!((f.lat, f.lng), (Some(43.41363), Some(-89.71238)));
    }

    // ---- The help-draw queue ----

    fn drawable(id: &str, area: Option<&str>, at: &str) -> Drawable {
        Drawable {
            id: id.into(),
            area: area.map(str::to_string),
            captured_at: Some(at.into()),
            ..Default::default()
        }
    }

    fn queue_of(out: &CoverageOut) -> Vec<(String, String, Why)> {
        out.help_draw
            .as_ref()
            .unwrap()
            .iter()
            .map(|h| (h.name.clone(), h.photo.clone(), h.why))
            .collect()
    }

    fn with_queue(mut out: CoverageOut, photos: &[Drawable]) -> CoverageOut {
        out.help_draw = Some(help_queue(&mut out.walls, photos));
        out
    }

    #[test]
    fn the_queue_picks_a_tapped_start_then_a_tag_then_the_newest_wall_photo() {
        let p = pack();
        let mut old = drawable("old", Some(FLATIRON), "2026-12-01T10:00:00Z");
        old.tagged = vec![BIG_FLAT_IRON.into()];
        let new = drawable("new", Some(FLATIRON), "2026-12-07T10:00:00Z");
        let mut tapped = drawable("tapped", Some(PEDESTAL), "2026-11-01T10:00:00Z");
        tapped.starts = vec![THE_FLATIRON.into()];
        let photos = [old, new, tapped];
        let out = with_queue(
            compute(
                &p,
                &[photo("old", Some(FLATIRON))],
                &[],
                &crag_admin(&[PARK]),
            ),
            &photos,
        );
        // Start first, then tagged; each its own photo, even an older one.
        assert_eq!(
            queue_of(&out),
            [
                ("The Flatiron".into(), "tapped".into(), Why::Start),
                ("Big Flat Iron".into(), "old".into(), Why::Tagged),
                ("Pedestal Route".into(), "tapped".into(), Why::Wall),
            ]
        );
        let flat = wall(&out, FLATIRON).missing.as_ref().unwrap();
        assert_eq!(flat[0].photo.as_deref(), Some("tapped"));
        assert_eq!(flat[1].photo.as_deref(), Some("old"));
        // The reason goes with each climb too, for Field Mode's to-do list.
        assert_eq!(flat[0].why, Some(Why::Start));
        assert_eq!(flat[1].why, Some(Why::Tagged));
        assert_eq!(
            wall(&out, PEDESTAL).missing.as_ref().unwrap()[0].why,
            Some(Why::Wall)
        );

        // With no start or tag, the newest photo of the wall.
        let photos = [
            drawable("old", Some(FLATIRON), "2026-12-01T10:00:00Z"),
            drawable("new", Some(FLATIRON), "2026-12-07T10:00:00Z"),
        ];
        let out = with_queue(compute(&p, &[], &[], &crag_admin(&[PARK])), &photos);
        let q = queue_of(&out);
        assert!(
            q.iter()
                .all(|(_, ph, why)| ph == "new" && *why == Why::Wall),
            "{q:?}"
        );
    }

    #[test]
    fn a_climb_with_no_photo_or_already_drawn_there_is_not_queued() {
        let p = pack();
        // The only Flatiron photo has Big Flat Iron drawn (the index hasn't caught up).
        let mut f = drawable("f", Some(FLATIRON), "2026-12-07T10:00:00Z");
        f.drawn = vec![BIG_FLAT_IRON.into()];
        f.tagged = vec![BIG_FLAT_IRON.into()];
        let out = with_queue(compute(&p, &[], &[], &crag_admin(&[PARK])), &[f]);
        let q = queue_of(&out);
        assert_eq!(q, [("The Flatiron".into(), "f".into(), Why::Wall)]);
        // The Far Wall and the Pedestal have no photos: they need photos first.
        assert_eq!(
            wall(&out, FAR_WALL).missing.as_ref().unwrap()[0].photo,
            None
        );
        assert_eq!(wall(&out, FAR_WALL).missing.as_ref().unwrap()[0].why, None);
        assert!(
            wall(&out, PEDESTAL)
                .missing
                .as_ref()
                .unwrap()
                .iter()
                .all(|c| c.photo.is_none())
        );
    }

    #[test]
    fn the_queue_covers_editable_walls_only_and_stops_at_the_limit() {
        let p = pack();
        // A crag admin of the Pedestal: Flatiron photos are not theirs to draw.
        let photos = [
            drawable("f", Some(FLATIRON), "2026-12-07T10:00:00Z"),
            drawable("ped", Some(PEDESTAL), "2026-12-07T10:00:00Z"),
        ];
        let out = with_queue(compute(&p, &[], &[], &crag_admin(&[PEDESTAL])), &photos);
        assert_eq!(
            queue_of(&out),
            [("Pedestal Route".into(), "ped".into(), Why::Wall)]
        );

        let mut walls = vec![];
        let mut out = compute(&p, &[photo("f", Some(FLATIRON))], &[], &super_admin());
        for w in &out.walls {
            if w.uuid == FLATIRON {
                let mut many = w.clone();
                many.missing = Some(
                    (0..MAX_HELP + 5)
                        .map(|i| MissingClimb {
                            uuid: format!("c{i}"),
                            name: format!("Climb {i}"),
                            grade: None,
                            photo: None,
                            why: None,
                        })
                        .collect(),
                );
                walls.push(many);
            }
        }
        out.walls = walls;
        let out = with_queue(
            out,
            &[drawable("f", Some(FLATIRON), "2026-12-07T10:00:00Z")],
        );
        let q = out.help_draw.unwrap();
        assert_eq!(q.len(), MAX_HELP);
        assert_eq!(q[0].name, "Climb 0", "left to right");
    }

    #[test]
    fn the_identify_page_links_here_after_no_coverage() {
        let store = include_str!("../web/app/store.js");
        assert!(store.contains("function coverageLink"));
        assert!(store.contains("/coverage${near}"));
        let identify = include_str!("../web/app/identify.js");
        assert!(identify.contains("coverageLink(entry)"));
        let history = include_str!("../web/app/history.js");
        assert!(history.contains("coverageLink(e)"));
    }
}
