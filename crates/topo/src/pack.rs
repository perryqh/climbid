//! Climb lookup in a climbid-data `pack.db` (read only).
//!
//! The pack format is climbid-data's `docs/pack-format.md`. Its tables are pinned
//! here as `contracts/pack-v3.sql` (and `pack-v2.sql`, still read); the tests
//! run this module's queries against databases made from them.

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Climb {
    pub uuid: String,
    pub name: String,
    pub area_uuid: String,
    pub grade: Option<String>,
    pub left_right_index: Option<i64>,
}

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

#[derive(Debug, Clone, PartialEq, Serialize)]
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
        let mut stmt =
            conn.prepare("SELECT uuid, name, area_uuid, yds_grade, left_right_index FROM climb")?;
        for row in stmt.query_map([], |r| {
            Ok(Climb {
                uuid: r.get(0)?,
                name: r.get(1)?,
                area_uuid: r.get(2)?,
                grade: r.get(3)?,
                left_right_index: r.get(4)?,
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

/// Great-circle distance in metres between two [lat, lng] points.
pub fn metres(a: [f64; 2], b: [f64; 2]) -> f64 {
    let (la, lb) = (a[0].to_radians(), b[0].to_radians());
    let dlat = lb - la;
    let dlng = (b[1] - a[1]).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlng / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

pub fn sort_left_to_right(v: &mut [&Climb]) {
    v.sort_by(|a, b| {
        let key = |c: &Climb| {
            (
                c.left_right_index.is_none(),
                c.left_right_index.unwrap_or(0),
            )
        };
        key(a)
            .cmp(&key(b))
            .then(a.name.cmp(&b.name))
            .then(a.uuid.cmp(&b.uuid))
    });
}

/// Test helper: an in-memory pack with the same tables climbid-data writes.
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
             INSERT INTO climb (uuid, area_uuid, name, yds_grade, left_right_index) VALUES
               ('{BIG_FLAT_IRON}', '{FLATIRON}', 'Big Flat Iron', '5.4', 2),
               ('{THE_FLATIRON}', '{FLATIRON}', 'The Flatiron', '5.6', 1),
               ('{PEDESTAL_CLIMB}', '{PEDESTAL}', 'Pedestal Route', '5.8', NULL),
               ('{FAR_CLIMB}', '{FAR_WALL}', 'Far Away', '5.10a', NULL),
               ('{WEST_CLIMB}', '{WEST_BLUFF}', 'Other Side', '5.7', NULL);"
        )
    }
}

/// The pack's schema version: `pack_meta.schema_version`, else the `manifest.json`
/// beside the database that climbid-data writes. `None` when neither has one.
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

#[cfg(test)]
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
}
