//! Climb lookup in a climbid-data `pack.db` (read only).
//!
//! The pack format is climbid-data's `docs/pack-format.md`. Its tables are pinned
//! here as `contracts/pack-v3.sql` (and `pack-v2.sql`, still read); the tests
//! run this module's queries against databases made from them.

#[cfg(feature = "native")]
use anyhow::{Context, Result, bail};
#[cfg(feature = "native")]
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[cfg(feature = "native")]
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Climb {
    pub uuid: String,
    pub name: String,
    pub area_uuid: String,
    pub grade: Option<String>,
    pub left_right_index: Option<i64>,
    /// A boulder problem: the pack's `climb_type` is `bouldering`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub boulder: bool,
}

/// The pack's `climb_type` for a boulder problem.
pub const BOULDERING: &str = "bouldering";

/// `OpenBeta`'s `left_right_index` when it doesn't know where a climb sits.
pub const UNKNOWN_LEFT_RIGHT: i64 = 999_999;

impl Climb {
    /// Where the climb sits left to right among its area's climbs, when `OpenBeta`
    /// knows: `None` for a missing index, a negative one, or [`UNKNOWN_LEFT_RIGHT`].
    pub fn known_left_right(&self) -> Option<i64> {
        self.left_right_index
            .filter(|i| (0..UNKNOWN_LEFT_RIGHT).contains(i))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub uuid: String,
    pub name: String,
    pub parent_uuid: Option<String>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
}

/// All areas and climbs of one pack, held in memory (a park is a few thousand rows).
#[derive(Debug, Default, Clone)]
pub struct Pack {
    pub climbs: HashMap<String, Climb>,
    pub areas: HashMap<String, Area>,
    /// Mountain Project id by area or climb uuid. Empty for packs built before
    /// climbid-data added the `mountain_project` table.
    pub mountain_project: HashMap<String, String>,
}

const MOUNTAIN_PROJECT: &str = "https://www.mountainproject.com";

/// climbid-data schema versions whose `area` and `climb` tables this module reads.
/// Versions 2 (trails, approaches) and 3 (the full-text index) only dropped
/// tables this module never read, so packs of any of them work.
pub const SUPPORTED_PACK_SCHEMA_VERSIONS: &[u32] = &[1, 2, 3];

#[cfg(feature = "native")]
impl Pack {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening pack {}", path.display()))?;
        check_schema_version(&conn, Some(path))
            .with_context(|| format!("checking pack {}", path.display()))?;
        Self::from_connection(&conn).with_context(|| format!("reading pack {}", path.display()))
    }

    pub fn from_connection(conn: &Connection) -> Result<Self> {
        let mut areas = HashMap::new();
        let mut stmt = conn.prepare("SELECT uuid, name, parent_uuid, lat, lng FROM area")?;
        for row in stmt.query_map([], |r| {
            Ok(Area {
                uuid: r.get(0)?,
                name: r.get(1)?,
                parent_uuid: r.get(2)?,
                lat: r.get(3)?,
                lng: r.get(4)?,
            })
        })? {
            let a = row?;
            areas.insert(a.uuid.clone(), a);
        }
        let mut climbs = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT uuid, name, area_uuid, yds_grade, left_right_index, climb_type FROM climb",
        )?;
        for row in stmt.query_map([], |r| {
            Ok(Climb {
                uuid: r.get(0)?,
                name: r.get(1)?,
                area_uuid: r.get(2)?,
                grade: r.get(3)?,
                left_right_index: r.get(4)?,
                boulder: r.get::<_, Option<String>>(5)?.as_deref() == Some(BOULDERING),
            })
        })? {
            let c = row?;
            climbs.insert(c.uuid.clone(), c);
        }
        let mut mountain_project = HashMap::new();
        let has_mp: bool = conn.query_row(
            "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'mountain_project'",
            [],
            |r| r.get(0),
        )?;
        if has_mp {
            let mut stmt = conn.prepare("SELECT uuid, mp_id FROM mountain_project")?;
            for row in
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            {
                let (uuid, id) = row?;
                // Digits only, so the id can't change the link's shape.
                if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                    mountain_project.insert(uuid, id);
                }
            }
        }
        Ok(Self {
            climbs,
            areas,
            mountain_project,
        })
    }
}

impl Pack {
    /// The climb's page on Mountain Project, when the pack has its id.
    pub fn climb_url(&self, uuid: &str) -> Option<String> {
        self.climbs.contains_key(uuid).then_some(())?;
        let id = self.mountain_project.get(uuid)?;
        Some(format!("{MOUNTAIN_PROJECT}/route/{id}"))
    }

    /// The area's page on Mountain Project, when the pack has its id.
    pub fn area_url(&self, uuid: &str) -> Option<String> {
        self.areas.contains_key(uuid).then_some(())?;
        let id = self.mountain_project.get(uuid)?;
        Some(format!("{MOUNTAIN_PROJECT}/area/{id}"))
    }

    /// Whether `area` is a boulder: it holds climbs of its own, and most of
    /// them are boulder problems.
    pub fn is_boulder_area(&self, area: &str) -> bool {
        let (problems, all) = self
            .climbs
            .values()
            .filter(|c| c.area_uuid == area)
            .fold((0, 0), |(p, n), c| (p + usize::from(c.boulder), n + 1));
        all > 0 && problems * 2 > all
    }

    /// True when `area` is `ancestor` or sits anywhere below it.
    pub fn area_within(&self, area: &str, ancestor: &str) -> bool {
        let mut cur = Some(area.to_string());
        let mut steps = 0;
        while let Some(a) = cur {
            if a == ancestor {
                return true;
            }
            steps += 1;
            if steps > 64 {
                return false; // a cycle in bad data
            }
            cur = self.areas.get(&a).and_then(|x| x.parent_uuid.clone());
        }
        false
    }

    /// Climbs in `area` and every area below it, in left-to-right order
    /// (climbs without an index last, then by name).
    pub fn climbs_within(&self, area: &str) -> Vec<&Climb> {
        let mut v: Vec<&Climb> = self
            .climbs
            .values()
            .filter(|c| self.area_within(&c.area_uuid, area))
            .collect();
        sort_left_to_right(&mut v);
        v
    }

    /// Formations next to `area`: its siblings under the same parent that hold climbs,
    /// nearest first, at most `limit`. Distance is from `near` (the photo's GPS) when
    /// given, else from the area itself; areas without coordinates come last, by name.
    /// At Devil's Lake one photo often spans several of these.
    pub fn neighbours(
        &self,
        area: &str,
        near: Option<[f64; 2]>,
        limit: usize,
    ) -> Vec<(&Area, Option<f64>)> {
        let Some(me) = self.areas.get(area) else {
            return Vec::new();
        };
        let Some(parent) = &me.parent_uuid else {
            return Vec::new();
        };
        let origin = near.or(me.lat.zip(me.lng).map(|(a, b)| [a, b]));
        let mut v: Vec<(&Area, Option<f64>)> = self
            .areas
            .values()
            .filter(|a| a.uuid != me.uuid && a.parent_uuid.as_ref() == Some(parent))
            .filter(|a| {
                self.climbs
                    .values()
                    .any(|c| self.area_within(&c.area_uuid, &a.uuid))
            })
            .map(|a| {
                let d = origin
                    .zip(a.lat.zip(a.lng))
                    .map(|(o, (lat, lng))| metres(o, [lat, lng]));
                (a, d)
            })
            .collect();
        v.sort_by(|(a, da), (b, db)| {
            (da.is_none(), da.unwrap_or(0.0))
                .partial_cmp(&(db.is_none(), db.unwrap_or(0.0)))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.name.cmp(&b.name))
        });
        v.truncate(limit);
        v
    }

    /// The parent of `area` (the crag its formation belongs to), or `area` itself at the top.
    pub fn parent_or_self<'a>(&'a self, area: &'a str) -> &'a str {
        self.areas
            .get(area)
            .and_then(|a| a.parent_uuid.as_deref())
            .unwrap_or(area)
    }

    /// Climbs whose name contains `query`, ignoring case. At most `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&Climb> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut v: Vec<&Climb> = self
            .climbs
            .values()
            .filter(|c| c.name.to_lowercase().contains(&q))
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name).then(a.uuid.cmp(&b.uuid)));
        v.truncate(limit);
        v
    }
}

pub use crate::geo::metres;

/// Sorts climbs left to right: by `OpenBeta`'s index where it knows it
/// ([`Climb::known_left_right`]), the rest after them, then by name and uuid.
/// The browser runs this too (`crates/lines-wasm`), so every list of a wall's
/// climbs comes out in the same order.
pub fn sort_left_to_right(v: &mut [&Climb]) {
    v.sort_by(|a, b| {
        let key = |c: &Climb| {
            let i = c.known_left_right();
            (i.is_none(), i.unwrap_or(0))
        };
        key(a)
            .cmp(&key(b))
            .then(a.name.cmp(&b.name))
            .then(a.uuid.cmp(&b.uuid))
    });
}

// ---- The climb catalogue the desk, Field Mode and the suggest page list from ----
//
// The server answers the desk's climb lists with these, and the browser runs
// the same code on the listing it keeps for no signal (issue 181), so a list
// can't come out differently on the phone.

/// One climb as the pages list it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct ClimbRow {
    pub uuid: String,
    pub name: String,
    pub grade: Option<String>,
    pub left_right_index: Option<i64>,
    /// A boulder problem: the desk marks it with a pin, not a line. Left out when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub boulder: bool,
}

impl From<&Climb> for ClimbRow {
    fn from(c: &Climb) -> Self {
        Self {
            uuid: c.uuid.clone(),
            name: c.name.clone(),
            grade: c.grade.clone(),
            left_right_index: c.left_right_index,
            boulder: c.boulder,
        }
    }
}

/// How far from a photo a formation can be and still be offered as its own.
pub const NEAREST_AREA_M: f64 = 400.0;

/// How many neighbouring formations to offer besides the photo's own.
pub const NEIGHBOURS: usize = 8;

/// The climbs to offer for one photo.
#[derive(Serialize, Debug, PartialEq)]
pub struct PhotoClimbs {
    pub area_name: Option<String>,
    /// Climbs tagged on the photo, left to right where `OpenBeta` knows the order.
    pub tagged: Vec<ClimbRow>,
    /// Other climbs, by formation: the photo's area, formations that already have a
    /// tagged or drawn climb, then the nearest neighbours. At Devil's Lake one
    /// photo often spans several formations.
    pub areas: Vec<AreaClimbs>,
}

/// One formation's climbs in [`PhotoClimbs`].
#[derive(Serialize, Debug, PartialEq)]
pub struct AreaClimbs {
    pub uuid: String,
    pub name: String,
    /// Why it is listed: "photo", "used" (holds a tagged or drawn climb) or "nearby".
    pub reason: &'static str,
    /// Metres from the photo's GPS (or from the photo's area), where both are known.
    pub distance_m: Option<f64>,
    pub climbs: Vec<ClimbRow>,
}

/// One climb in a [`Listing`], with its area.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ListedClimb {
    #[serde(flatten)]
    pub climb: ClimbRow,
    pub area_uuid: Option<String>,
}

/// Every climb and area, as `/desk/api/climbs/all` sends them: what a phone
/// keeps to search and list walls with no signal.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub climbs: Vec<ListedClimb>,
    pub areas: Vec<Area>,
}

/// A wall near the phone: an area holding climbs, and how far away it is.
#[derive(Serialize, Debug, PartialEq)]
pub struct NearWall {
    pub uuid: String,
    pub name: String,
    pub distance_m: f64,
}

impl Pack {
    /// Every climb (by name) and area (by uuid).
    pub fn listing(&self) -> Listing {
        let mut climbs: Vec<ListedClimb> = self
            .climbs
            .values()
            .map(|c| ListedClimb {
                climb: ClimbRow::from(c),
                area_uuid: Some(c.area_uuid.clone()),
            })
            .collect();
        climbs.sort_by(|a, b| {
            (a.climb.name.as_str(), a.climb.uuid.as_str())
                .cmp(&(b.climb.name.as_str(), b.climb.uuid.as_str()))
        });
        let mut areas: Vec<Area> = self.areas.values().cloned().collect();
        areas.sort_by(|a, b| a.uuid.cmp(&b.uuid));
        Listing { climbs, areas }
    }

    /// The pack a [`Listing`] describes (no Mountain Project ids). A climb with
    /// no area is kept, in no area, so search still finds it.
    pub fn from_listing(l: Listing) -> Self {
        Self {
            climbs: l
                .climbs
                .into_iter()
                .map(|c| {
                    let climb = Climb {
                        uuid: c.climb.uuid,
                        name: c.climb.name,
                        area_uuid: c.area_uuid.unwrap_or_default(),
                        grade: c.climb.grade,
                        left_right_index: c.climb.left_right_index,
                        boulder: c.climb.boulder,
                    };
                    (climb.uuid.clone(), climb)
                })
                .collect(),
            areas: l.areas.into_iter().map(|a| (a.uuid.clone(), a)).collect(),
            mountain_project: HashMap::new(),
        }
    }

    /// The formation holding climbs whose position is nearest `gps`, within
    /// [`NEAREST_AREA_M`].
    pub fn nearest_area(&self, gps: [f64; 2]) -> Option<String> {
        let holding: HashSet<&str> = self.climbs.values().map(|c| c.area_uuid.as_str()).collect();
        self.areas
            .values()
            .filter(|a| holding.contains(a.uuid.as_str()))
            .filter_map(|a| {
                let d = metres(gps, [a.lat?, a.lng?]);
                (d <= NEAREST_AREA_M).then_some((a, d))
            })
            .min_by(|x, y| x.1.total_cmp(&y.1).then(x.0.uuid.cmp(&y.0.uuid)))
            .map(|(a, _)| a.uuid.clone())
    }

    /// Tagged climbs in the order the pages list them: the ones the pack knows
    /// left to right, then the rest in tag order with the name they were tagged
    /// with. A climb tagged twice is listed once.
    pub fn tagged_order(&self, tags: &[(String, String)]) -> Vec<ClimbRow> {
        let mut known: Vec<&Climb> = Vec::new();
        for (uuid, _) in tags {
            if let Some(c) = self.climbs.get(uuid)
                && !known.iter().any(|k| k.uuid == c.uuid)
            {
                known.push(c);
            }
        }
        sort_left_to_right(&mut known);
        let mut out: Vec<ClimbRow> = known.into_iter().map(ClimbRow::from).collect();
        for (uuid, name) in tags {
            if !out.iter().any(|c| &c.uuid == uuid) {
                out.push(ClimbRow {
                    uuid: uuid.clone(),
                    name: name.clone(),
                    grade: None,
                    left_right_index: None,
                    boulder: false,
                });
            }
        }
        out
    }

    /// The climbs to offer for a photo of `area` taken at `gps`, with `on_photo`
    /// already tagged or drawn on it. With no `area`, the formation nearest `gps`
    /// (within [`NEAREST_AREA_M`]) stands in.
    pub fn photo_climbs(
        &self,
        area: Option<&str>,
        gps: Option<[f64; 2]>,
        on_photo: &[String],
    ) -> PhotoClimbs {
        let area = area
            .filter(|a| self.areas.contains_key(*a))
            .map(str::to_string)
            .or_else(|| self.nearest_area(gps?));
        let mut tagged: Vec<&Climb> = on_photo.iter().filter_map(|u| self.climbs.get(u)).collect();
        sort_left_to_right(&mut tagged);
        let tagged: Vec<ClimbRow> = tagged.into_iter().map(ClimbRow::from).collect();
        let areas = self.groups(area.as_deref(), gps, on_photo, &tagged);
        PhotoClimbs {
            area_name: area
                .as_deref()
                .and_then(|a| self.areas.get(a))
                .map(|a| a.name.clone()),
            tagged,
            areas,
        }
    }

    /// The climb groups: the photo's `area`, formations of the `drawn` and
    /// `tagged` climbs, then `area`'s nearest neighbours (from `gps` when known).
    /// A climb shows once: in `tagged`, or else under the first group that holds it.
    pub fn groups(
        &self,
        area: Option<&str>,
        gps: Option<[f64; 2]>,
        drawn: &[String],
        tagged: &[ClimbRow],
    ) -> Vec<AreaClimbs> {
        let mut order: Vec<(String, &'static str, Option<f64>)> = Vec::new();
        let mut push = |uuid: &str, reason, d| {
            if self.areas.contains_key(uuid) && !order.iter().any(|(u, _, _)| u == uuid) {
                order.push((uuid.to_string(), reason, d));
            }
        };
        if let Some(a) = area {
            push(a, "photo", None);
        }
        for uuid in tagged.iter().map(|c| &c.uuid).chain(drawn) {
            if let Some(c) = self.climbs.get(uuid) {
                push(&c.area_uuid, "used", None);
            }
        }
        if let Some(a) = area {
            for (n, d) in self.neighbours(a, gps, NEIGHBOURS) {
                push(&n.uuid, "nearby", d);
            }
        }
        let mut seen: HashSet<String> = tagged.iter().map(|c| c.uuid.clone()).collect();
        order
            .into_iter()
            .filter_map(|(uuid, reason, distance_m)| {
                let climbs: Vec<ClimbRow> = self
                    .climbs_within(&uuid)
                    .into_iter()
                    .filter(|c| seen.insert(c.uuid.clone()))
                    .map(ClimbRow::from)
                    .collect();
                // The photo's own area stays even when every climb in it is already tagged.
                (reason == "photo" || !climbs.is_empty()).then(|| AreaClimbs {
                    name: self.areas[&uuid].name.clone(),
                    uuid,
                    reason,
                    distance_m: distance_m.map(f64::round),
                    climbs,
                })
            })
            .collect()
    }

    /// Where an area is: its own point, or its nearest ancestor's.
    pub fn place_of(&self, area: &str) -> Option<[f64; 2]> {
        let mut cur = self.areas.get(area);
        for _ in 0..64 {
            let a = cur?;
            if let (Some(lat), Some(lng)) = (a.lat, a.lng) {
                return Some([lat, lng]);
            }
            cur = a.parent_uuid.as_deref().and_then(|p| self.areas.get(p));
        }
        None
    }

    /// The walls (areas holding climbs themselves) within `reach_m` of `gps`,
    /// nearest first (ties by name), at most `max`. A wall with no point of its
    /// own is placed at its nearest placed ancestor.
    pub fn walls_near(&self, gps: [f64; 2], reach_m: f64, max: usize) -> Vec<NearWall> {
        let holding: HashSet<&str> = self.climbs.values().map(|c| c.area_uuid.as_str()).collect();
        let mut v: Vec<NearWall> = holding
            .into_iter()
            .filter_map(|uuid| {
                let a = self.areas.get(uuid)?;
                let d = metres(gps, self.place_of(uuid)?);
                (d <= reach_m).then(|| NearWall {
                    uuid: a.uuid.clone(),
                    name: a.name.clone(),
                    distance_m: d,
                })
            })
            .collect();
        v.sort_by(|a, b| {
            a.distance_m
                .total_cmp(&b.distance_m)
                .then(a.name.cmp(&b.name))
                .then(a.uuid.cmp(&b.uuid))
        });
        v.truncate(max);
        v
    }

    /// The climbs of `area` itself (not the areas below it), left to right.
    pub fn climbs_in(&self, area: &str) -> Vec<&Climb> {
        let mut v: Vec<&Climb> = self
            .climbs
            .values()
            .filter(|c| c.area_uuid == area)
            .collect();
        sort_left_to_right(&mut v);
        v
    }
}

/// Test helper: an in-memory pack with the same tables climbid-data writes.
#[cfg(feature = "native")]
#[doc(hidden)]
pub mod testing {
    use rusqlite::Connection;

    pub const PARK: &str = "00000000-0000-4000-8000-000000000001";
    pub const FLATIRON: &str = "2a82b15c-6cae-57d6-a74f-d83fd841eac0";
    pub const PEDESTAL: &str = "00000000-0000-4000-8000-000000000003";
    pub const BIG_FLAT_IRON: &str = "8d002171-91e2-571a-b168-d055a6ebeebc";
    pub const THE_FLATIRON: &str = "d2b37cb1-3d2c-5dbd-81b6-cb950ecf1fa2";
    pub const PEDESTAL_CLIMB: &str = "00000000-0000-4000-8000-0000000000c3";
    pub const FAR_WALL: &str = "00000000-0000-4000-8000-000000000004";
    pub const EMPTY_WALL: &str = "00000000-0000-4000-8000-000000000005";
    pub const WEST_BLUFF: &str = "00000000-0000-4000-8000-000000000006";
    pub const WEST_CLIMB: &str = "00000000-0000-4000-8000-0000000000c6";
    pub const FAR_CLIMB: &str = "00000000-0000-4000-8000-0000000000c4";
    /// A boulder, away from the walls, with two problems.
    pub const EGG: &str = "00000000-0000-4000-8000-000000000007";
    pub const EGG_SIT: &str = "00000000-0000-4000-8000-0000000000c7";
    pub const EGG_STAND: &str = "00000000-0000-4000-8000-0000000000c8";

    pub fn connection() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(&sql()).unwrap();
        c
    }

    /// Writes the same tables to a file, for tests that need a path.
    pub fn write(path: &std::path::Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(&sql()).unwrap();
    }

    fn sql() -> String {
        format!(
            "CREATE TABLE area (uuid TEXT PRIMARY KEY, name TEXT NOT NULL, parent_uuid TEXT,
                                depth INTEGER, is_leaf INTEGER, lat REAL, lng REAL, total_climbs INTEGER);
             CREATE TABLE climb (uuid TEXT PRIMARY KEY, area_uuid TEXT NOT NULL, name TEXT NOT NULL,
                                 yds_grade TEXT, climb_type TEXT, description TEXT,
                                 left_right_index INTEGER, lat REAL, lng REAL, safety_rating TEXT);
             INSERT INTO area (uuid, name, parent_uuid, lat, lng) VALUES
               ('{PARK}', 'East Bluff', NULL, 43.4136, -89.7124),
               ('{FLATIRON}', '4. Flatiron', '{PARK}', 43.41363, -89.71238),
               ('{PEDESTAL}', '05: Pedestal Buttress', '{PARK}', 43.41372, -89.71205),
               ('{FAR_WALL}', '12: Far Wall', '{PARK}', 43.4170, -89.7050),
               ('{EMPTY_WALL}', '06: Empty Wall', '{PARK}', 43.41364, -89.71239),
               ('{WEST_BLUFF}', 'West Bluff', NULL, 43.42, -89.74);
             INSERT INTO climb (uuid, area_uuid, name, yds_grade, left_right_index, climb_type) VALUES
               ('{BIG_FLAT_IRON}', '{FLATIRON}', 'Big Flat Iron', '5.4', 2, 'trad'),
               ('{THE_FLATIRON}', '{FLATIRON}', 'The Flatiron', '5.6', 1, 'trad'),
               ('{PEDESTAL_CLIMB}', '{PEDESTAL}', 'Pedestal Route', '5.8', NULL, NULL),
               ('{FAR_CLIMB}', '{FAR_WALL}', 'Far Away', '5.10a', NULL, 'sport'),
               ('{WEST_CLIMB}', '{WEST_BLUFF}', 'Other Side', '5.7', NULL, 'trad');"
        )
    }

    /// The pack of [`connection`] with a boulder too: [`EGG`], away from the
    /// walls, with two problems.
    pub fn with_boulder() -> Connection {
        let c = connection();
        c.execute_batch(&boulder_sql()).unwrap();
        c
    }

    /// [`with_boulder`]'s tables, written to a file.
    pub fn write_with_boulder(path: &std::path::Path) {
        write(path);
        Connection::open(path)
            .unwrap()
            .execute_batch(&boulder_sql())
            .unwrap();
    }

    fn boulder_sql() -> String {
        format!(
            "INSERT INTO area (uuid, name, parent_uuid, lat, lng) VALUES
               ('{EGG}', 'The Egg', NULL, 43.40, -89.70);
             INSERT INTO climb (uuid, area_uuid, name, yds_grade, left_right_index, climb_type) VALUES
               ('{EGG_SIT}', '{EGG}', 'Egg Sit', 'V3', 2, 'bouldering'),
               ('{EGG_STAND}', '{EGG}', 'Egg Stand', 'V1', 1, 'bouldering');"
        )
    }
}

/// The pack's schema version: `pack_meta.schema_version`, else the `manifest.json`
/// beside the database that climbid-data writes. `None` when neither has one.
#[cfg(feature = "native")]
pub fn schema_version(conn: &Connection, path: Option<&Path>) -> Result<Option<u32>> {
    let has_meta: bool = conn.query_row(
        "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'pack_meta'",
        [],
        |r| r.get(0),
    )?;
    if has_meta {
        let row: Option<String> = conn
            .query_row(
                "SELECT value FROM pack_meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .ok();
        if let Some(v) = row {
            let v = v
                .trim()
                .parse()
                .with_context(|| format!("pack_meta.schema_version {v:?} is not a number"))?;
            return Ok(Some(v));
        }
    }
    let Some(path) = path else {
        return Ok(None);
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    let m = dir.join("manifest.json");
    if m.is_file() {
        let text =
            std::fs::read_to_string(&m).with_context(|| format!("reading {}", m.display()))?;
        let v: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", m.display()))?;
        if let Some(n) = v.get("schema_version").and_then(serde_json::Value::as_u64) {
            return Ok(Some(u32::try_from(n).unwrap_or(u32::MAX)));
        }
    }
    Ok(None)
}

/// Fails on a pack schema version this module wasn't written for. A pack with no
/// version anywhere predates the contract (built before 2026-12-03) and is read as
/// version 1, with a warning.
#[cfg(feature = "native")]
pub fn check_schema_version(conn: &Connection, path: Option<&Path>) -> Result<()> {
    match schema_version(conn, path)? {
        Some(v) if SUPPORTED_PACK_SCHEMA_VERSIONS.contains(&v) => Ok(()),
        Some(v) => bail!(
            "pack schema_version {v} is not supported (this reader knows \
             {SUPPORTED_PACK_SCHEMA_VERSIONS:?}); pin the new contracts/pack-v{v}.sql and update pack.rs"
        ),
        None => {
            eprintln!(
                "warning: pack has no schema_version (built before it was recorded); reading it as 1"
            );
            Ok(())
        }
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::testing::*;
    use super::*;

    const PINNED: &str = include_str!("../../../contracts/pack-v3.sql");
    const PINNED_V2: &str = include_str!("../../../contracts/pack-v2.sql");

    /// A database made from the pinned climbid-data schema, with one area and climb.
    fn contract_db(version: Option<&str>) -> Connection {
        db_from(PINNED, version)
    }

    fn db_from(schema: &str, version: Option<&str>) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(schema).unwrap();
        c.execute_batch(
            "INSERT INTO area (uuid, name, parent_uuid, depth, is_leaf, lat, lng, total_climbs)
               VALUES ('a', 'Wall', NULL, 0, 1, 43.4, -89.7, 1);
             INSERT INTO climb (uuid, area_uuid, name, yds_grade, left_right_index)
               VALUES ('c', 'a', 'Route', '5.7', 1);",
        )
        .unwrap();
        if let Some(v) = version {
            c.execute(
                "INSERT INTO pack_meta (key, value) VALUES ('schema_version', ?1)",
                [v],
            )
            .unwrap();
        }
        c
    }

    #[test]
    fn reads_a_pack_made_from_the_pinned_schema() {
        let c = contract_db(Some("3"));
        check_schema_version(&c, None).unwrap();
        // A version 1 pack (the one deployed before the trails were dropped) still opens.
        check_schema_version(&contract_db(Some("1")), None).unwrap();
        // So does a version 2 pack, made from its own pinned schema (it still
        // has the full-text index this module never read).
        let v2 = db_from(PINNED_V2, Some("2"));
        check_schema_version(&v2, None).unwrap();
        assert_eq!(Pack::from_connection(&v2).unwrap().climbs.len(), 1);
        let p = Pack::from_connection(&c).unwrap();
        assert_eq!(p.climbs["c"].grade.as_deref(), Some("5.7"));
        assert_eq!(p.areas["a"].lat, Some(43.4));
    }

    #[test]
    fn reads_which_climbs_are_boulder_problems_and_which_areas_are_boulders() {
        use super::testing as pk;
        let p = Pack::from_connection(&pk::with_boulder()).unwrap();
        assert!(p.climbs[pk::EGG_SIT].boulder && p.climbs[pk::EGG_STAND].boulder);
        assert!(!p.climbs[pk::BIG_FLAT_IRON].boulder);
        assert!(
            !p.climbs[pk::PEDESTAL_CLIMB].boulder,
            "no type is no boulder"
        );
        assert!(p.is_boulder_area(pk::EGG));
        assert!(!p.is_boulder_area(pk::FLATIRON));
        assert!(!p.is_boulder_area(pk::EMPTY_WALL), "no climbs, no boulder");
        assert!(!p.is_boulder_area(pk::PARK), "only its own climbs count");
        // The flag reaches the rows the pages list, and back.
        let row = ClimbRow::from(&p.climbs[pk::EGG_SIT]);
        assert!(row.boulder);
        let back = Pack::from_listing(p.listing());
        assert!(back.climbs[pk::EGG_SIT].boulder && back.is_boulder_area(pk::EGG));
        let json = serde_json::to_value(ClimbRow::from(&p.climbs[pk::BIG_FLAT_IRON])).unwrap();
        assert!(json.get("boulder").is_none(), "{json}");
    }

    #[test]
    fn links_to_mountain_project_when_the_pack_has_ids() {
        let c = contract_db(Some("3"));
        c.execute_batch(
            "INSERT INTO mountain_project (uuid, kind, mp_id) VALUES
               ('a', 'area', '105731932'), ('c', 'climb', '105732012'),
               ('gone', 'climb', '1'), ('x', 'climb', '1/../../evil');",
        )
        .unwrap();
        let p = Pack::from_connection(&c).unwrap();
        assert_eq!(
            p.climb_url("c").as_deref(),
            Some("https://www.mountainproject.com/route/105732012")
        );
        assert_eq!(
            p.area_url("a").as_deref(),
            Some("https://www.mountainproject.com/area/105731932")
        );
        // An area id is never a route link, and ids that aren't digits are dropped.
        assert_eq!(p.climb_url("a"), None);
        assert!(!p.mountain_project.contains_key("x"));
    }

    #[test]
    fn a_pack_without_mountain_project_ids_still_reads() {
        let p = Pack::from_connection(&connection()).unwrap();
        assert!(p.mountain_project.is_empty());
        assert_eq!(p.climb_url(BIG_FLAT_IRON), None);
    }

    #[test]
    fn pinned_schema_is_a_supported_version() {
        let first = PINNED.lines().next().unwrap();
        let v: u32 = first
            .trim_start_matches("-- pack.db schema, version ")
            .trim_end_matches('.')
            .parse()
            .unwrap();
        assert!(SUPPORTED_PACK_SCHEMA_VERSIONS.contains(&v));
    }

    #[test]
    fn rejects_an_unsupported_schema_version() {
        let err = check_schema_version(&contract_db(Some("4")), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("schema_version 4 is not supported"),
            "{err}"
        );
    }

    #[test]
    fn falls_back_to_the_manifest_beside_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("devils_lake.db");
        contract_db(None)
            .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
            .unwrap();
        std::fs::write(dir.path().join("manifest.json"), r#"{"schema_version": 4}"#).unwrap();
        let err = format!("{:#}", Pack::open(&db).unwrap_err());
        assert!(err.contains("schema_version 4 is not supported"), "{err}");

        std::fs::write(dir.path().join("manifest.json"), r#"{"schema_version": 1}"#).unwrap();
        assert_eq!(Pack::open(&db).unwrap().climbs.len(), 1);

        // The old app's `<stem>_manifest.json` is not read any more.
        std::fs::remove_file(dir.path().join("manifest.json")).unwrap();
        std::fs::write(
            dir.path().join("devils_lake_manifest.json"),
            r#"{"schema_version": 4}"#,
        )
        .unwrap();
        assert_eq!(Pack::open(&db).unwrap().climbs.len(), 1);
    }

    #[test]
    fn a_pack_with_no_version_anywhere_is_read() {
        let c = contract_db(None);
        assert_eq!(schema_version(&c, None).unwrap(), None);
        check_schema_version(&c, None).unwrap();
    }

    #[test]
    fn climbs_within_area_are_left_to_right() {
        let p = Pack::from_connection(&connection()).unwrap();
        let names: Vec<_> = p
            .climbs_within(FLATIRON)
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["The Flatiron", "Big Flat Iron"]);
        assert_eq!(p.climbs_within(PARK).len(), 4);
        assert_eq!(p.climbs_within(WEST_BLUFF).len(), 1);
    }

    #[test]
    fn neighbours_are_sibling_formations_nearest_first() {
        let p = Pack::from_connection(&connection()).unwrap();
        let n: Vec<_> = p
            .neighbours(FLATIRON, None, 10)
            .iter()
            .map(|(a, d)| (a.name.as_str(), d.map(f64::round)))
            .collect();
        // Empty Wall has no climbs, so it isn't offered.
        assert_eq!(n[0].0, "05: Pedestal Buttress");
        assert!(n[0].1.unwrap() < 40.0, "{n:?}");
        assert_eq!(n[1].0, "12: Far Wall");
        assert_eq!(n.len(), 2);
        // From a photo taken right under Far Wall, it comes first.
        let n = p.neighbours(PEDESTAL, Some([43.4170, -89.7050]), 1);
        assert_eq!(n[0].0.name, "12: Far Wall");
        let left = p.neighbours(PARK, None, 10);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(p.parent_or_self(FLATIRON), PARK);
        assert_eq!(p.parent_or_self(PARK), PARK);
    }

    #[test]
    fn area_within_walks_parents() {
        let p = Pack::from_connection(&connection()).unwrap();
        assert!(p.area_within(FLATIRON, PARK));
        assert!(!p.area_within(FLATIRON, PEDESTAL));
    }

    #[test]
    fn search_ignores_case() {
        let p = Pack::from_connection(&connection()).unwrap();
        assert_eq!(p.search("flat", 10).len(), 2);
        let left = p.search("  ", 10);
        assert!(left.is_empty(), "{left:?}");
    }

    fn test_pack() -> Pack {
        Pack::from_connection(&connection()).unwrap()
    }

    fn climb(uuid: &str, name: &str, lr: Option<i64>) -> Climb {
        Climb {
            uuid: uuid.into(),
            name: name.into(),
            area_uuid: "a".into(),
            grade: None,
            left_right_index: lr,
            boulder: false,
        }
    }

    #[test]
    fn left_to_right_puts_unknown_and_placeholder_indexes_last() {
        let (a, b, c, d, e) = (
            climb("1", "Zed", Some(2)),
            climb("2", "Alpha", Some(UNKNOWN_LEFT_RIGHT)),
            climb("3", "Bravo", None),
            climb("4", "Yak", Some(0)),
            climb("5", "Aaron", Some(-3)),
        );
        let mut v = vec![&a, &b, &c, &d, &e];
        sort_left_to_right(&mut v);
        let names: Vec<&str> = v.iter().map(|c| c.name.as_str()).collect();
        // Known indexes in order, then the rest by name.
        assert_eq!(names, ["Yak", "Zed", "Aaron", "Alpha", "Bravo"]);
    }

    #[test]
    fn a_listing_round_trips_and_keeps_climbs_with_no_area() {
        let p = test_pack();
        let l = p.listing();
        assert_eq!(l.climbs.len(), p.climbs.len());
        assert!(
            l.climbs
                .windows(2)
                .all(|w| w[0].climb.name <= w[1].climb.name)
        );
        assert!(l.areas.windows(2).all(|w| w[0].uuid < w[1].uuid));
        let back =
            Pack::from_listing(serde_json::from_str(&serde_json::to_string(&l).unwrap()).unwrap());
        assert_eq!(back.climbs, p.climbs);
        assert_eq!(back.areas, p.areas);
        // The listing a desk with no pack sends: tagged climbs, no areas.
        let bare: Listing = serde_json::from_str(
            r#"{"climbs":[{"uuid":"local:x","name":"Mystery Crack","grade":null,"left_right_index":null,"area_uuid":null}],"areas":[]}"#,
        )
        .unwrap();
        let p = Pack::from_listing(bare);
        assert_eq!(p.search("mystery", 30)[0].uuid, "local:x");
        assert_eq!(p.walls_near([43.41, -89.71], 1e6, 6), vec![]);
    }

    #[test]
    fn the_nearest_area_holds_climbs_and_is_close() {
        let p = test_pack();
        // Empty Wall is nearer the Flatiron point but holds no climbs.
        assert_eq!(
            p.nearest_area([43.41364, -89.71239]).as_deref(),
            Some(FLATIRON)
        );
        assert_eq!(
            p.nearest_area([43.41372, -89.71205]).as_deref(),
            Some(PEDESTAL)
        );
        assert_eq!(p.nearest_area([43.0, -89.0]), None, "too far");
    }

    #[test]
    fn tagged_climbs_go_left_to_right_then_unknown_in_tag_order() {
        let p = test_pack();
        let tags = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter()
                .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
                .collect()
        };
        let out = p.tagged_order(&tags(&[
            ("local:z", "Zig"),
            (BIG_FLAT_IRON, "Big"),
            (THE_FLATIRON, "The"),
            ("local:a", "Ant"),
            (BIG_FLAT_IRON, "again"),
        ]));
        let names: Vec<&str> = out.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["The Flatiron", "Big Flat Iron", "Zig", "Ant"]);
        assert_eq!(
            out[0].grade.as_deref(),
            Some("5.6"),
            "known climbs carry the pack's details"
        );
    }

    #[test]
    fn photo_climbs_list_the_area_then_used_then_nearby() {
        let p = test_pack();
        let out = p.photo_climbs(Some(FLATIRON), None, &[PEDESTAL_CLIMB.to_string()]);
        assert_eq!(out.area_name.as_deref(), Some("4. Flatiron"));
        assert_eq!(out.tagged.len(), 1);
        let reasons: Vec<(&str, &str)> = out
            .areas
            .iter()
            .map(|a| (a.name.as_str(), a.reason))
            .collect();
        assert_eq!(reasons[0], ("4. Flatiron", "photo"));
        assert!(reasons.contains(&("12: Far Wall", "nearby")));
        // The tagged climb isn't listed again under its own formation.
        assert!(
            out.areas
                .iter()
                .all(|a| a.climbs.iter().all(|c| c.uuid != PEDESTAL_CLIMB))
        );
        let flatiron: Vec<&str> = out.areas[0]
            .climbs
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(flatiron, ["The Flatiron", "Big Flat Iron"]);
        // With no area, the formation nearest the GPS stands in.
        let out = p.photo_climbs(None, Some([43.41372, -89.71205]), &[]);
        assert_eq!(out.area_name.as_deref(), Some("05: Pedestal Buttress"));
        // An unknown area and no GPS: nothing but the tags.
        let out = p.photo_climbs(Some("nope"), None, &[]);
        assert_eq!(out.area_name, None);
        assert_eq!(out.areas, vec![]);
    }

    #[test]
    fn walls_near_are_areas_with_climbs_nearest_first_within_reach() {
        let p = test_pack();
        let near = p.walls_near([43.41363, -89.71238], 150.0, 6);
        let names: Vec<&str> = near.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["4. Flatiron", "05: Pedestal Buttress"]);
        assert!(near[0].distance_m < 1.0 && near[1].distance_m > 20.0);
        assert_eq!(p.walls_near([43.41363, -89.71238], 150.0, 1).len(), 1);
        let far = p.walls_near([43.41363, -89.71238], 1000.0, 6);
        assert!(far.iter().any(|w| w.uuid == FAR_WALL));
        assert!(
            far.iter().all(|w| w.uuid != EMPTY_WALL),
            "no climbs, not a wall to tag"
        );
    }

    #[test]
    fn a_wall_without_a_point_is_placed_at_its_ancestor() {
        let mut p = test_pack();
        p.areas.get_mut(PEDESTAL).unwrap().lat = None;
        assert_eq!(p.place_of(PEDESTAL), Some([43.4136, -89.7124]));
        assert_eq!(p.place_of("nope"), None);
        let near = p.walls_near([43.4136, -89.7124], 1.0, 6);
        assert_eq!(
            near.iter().map(|w| w.uuid.as_str()).collect::<Vec<_>>(),
            [PEDESTAL]
        );
    }

    #[test]
    fn climbs_in_an_area_are_its_own_left_to_right() {
        let p = test_pack();
        let v: Vec<&str> = p
            .climbs_in(FLATIRON)
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(v, ["The Flatiron", "Big Flat Iron"]);
        assert_eq!(
            p.climbs_in(PARK),
            Vec::<&Climb>::new(),
            "not the climbs below it"
        );
    }
}
