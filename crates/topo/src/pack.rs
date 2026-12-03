//! Climb lookup in a crag-pack `pack.db` (read only).

use anyhow::{Context, Result};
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Area {
    pub uuid: String,
    pub name: String,
    pub parent_uuid: Option<String>,
}

/// All areas and climbs of one pack, held in memory (a park is a few thousand rows).
#[derive(Debug, Default, Clone)]
pub struct Pack {
    pub climbs: HashMap<String, Climb>,
    pub areas: HashMap<String, Area>,
}

impl Pack {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening pack {}", path.display()))?;
        Self::from_connection(&conn).with_context(|| format!("reading pack {}", path.display()))
    }

    pub fn from_connection(conn: &Connection) -> Result<Self> {
        let mut areas = HashMap::new();
        let mut stmt = conn.prepare("SELECT uuid, name, parent_uuid FROM area")?;
        for row in stmt.query_map([], |r| {
            Ok(Area {
                uuid: r.get(0)?,
                name: r.get(1)?,
                parent_uuid: r.get(2)?,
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
        Ok(Self { climbs, areas })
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

/// Test helper: an in-memory pack with the same tables crag-pack writes.
#[doc(hidden)]
pub mod testing {
    use rusqlite::Connection;

    pub const PARK: &str = "00000000-0000-4000-8000-000000000001";
    pub const FLATIRON: &str = "2a82b15c-6cae-57d6-a74f-d83fd841eac0";
    pub const PEDESTAL: &str = "00000000-0000-4000-8000-000000000003";
    pub const BIG_FLAT_IRON: &str = "8d002171-91e2-571a-b168-d055a6ebeebc";
    pub const THE_FLATIRON: &str = "d2b37cb1-3d2c-5dbd-81b6-cb950ecf1fa2";
    pub const PEDESTAL_CLIMB: &str = "00000000-0000-4000-8000-0000000000c3";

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
             INSERT INTO area (uuid, name, parent_uuid) VALUES
               ('{PARK}', 'East Bluff', NULL),
               ('{FLATIRON}', '4. Flatiron', '{PARK}'),
               ('{PEDESTAL}', '05: Pedestal Buttress', '{PARK}');
             INSERT INTO climb (uuid, area_uuid, name, yds_grade, left_right_index) VALUES
               ('{BIG_FLAT_IRON}', '{FLATIRON}', 'Big Flat Iron', '5.4', 2),
               ('{THE_FLATIRON}', '{FLATIRON}', 'The Flatiron', '5.6', 1),
               ('{PEDESTAL_CLIMB}', '{PEDESTAL}', 'Pedestal Route', '5.8', NULL);"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn climbs_within_area_are_left_to_right() {
        let p = Pack::from_connection(&connection()).unwrap();
        let names: Vec<_> = p
            .climbs_within(FLATIRON)
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["The Flatiron", "Big Flat Iron"]);
        assert_eq!(p.climbs_within(PARK).len(), 3);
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
        assert!(p.search("  ", 10).is_empty());
    }
}
