-- pack.db schema, version 3.
--
-- This is the published contract for pack.db. climbid-data writes exactly these
-- tables (crates/climbid-data-core/tests/schema_contract.rs checks it), and
-- consumers pin a copy of this file and test their queries against it.
--
-- pack_meta holds key/value rows. Every pack.db has:
--   schema_version   this file's version, as text ("3")
--   root_uuid        the OpenBeta area the pack was built from
--   max_depth        deepest area depth below the root
--
-- Version 3 removed the climb_fts full-text index (only the old Android app
-- searched it). The area, climb, pack_meta and mountain_project tables are the
-- same as in version 2. mountain_project was added within version 2, so a
-- reader that also takes version 2 packs should check for it before reading it.
--
-- Version 2 removed version 1's trail_nodes, trail_edges, pois and approaches
-- tables (and the basemaps beside pack.db).
--
-- See docs/pack-format.md for what each version guarantees and when it bumps.

CREATE TABLE area (
  uuid         TEXT NOT NULL,
  name         TEXT NOT NULL,
  parent_uuid  TEXT,
  depth        INTEGER NOT NULL,
  is_leaf      INTEGER NOT NULL,
  lat          REAL,
  lng          REAL,
  total_climbs INTEGER NOT NULL,
  PRIMARY KEY(uuid)
);

CREATE TABLE climb (
  uuid             TEXT NOT NULL,
  area_uuid        TEXT NOT NULL,
  name             TEXT NOT NULL,
  yds_grade        TEXT,
  climb_type       TEXT,
  description      TEXT,
  left_right_index INTEGER,
  lat              REAL,
  lng              REAL,
  safety_rating    TEXT,
  PRIMARY KEY(uuid)
);

CREATE TABLE pack_meta (
  key   TEXT NOT NULL,
  value TEXT,
  PRIMARY KEY(key)
);

-- Mountain Project's id for an area or climb, when OpenBeta has one. One row per
-- OpenBeta uuid that has an id; most have none outside Mountain Project's data.
--   kind   'area' or 'climb' (which table uuid is in)
--   mp_id  digits only; links are https://www.mountainproject.com/area/<mp_id>
--          and https://www.mountainproject.com/route/<mp_id>
CREATE TABLE mountain_project (
  uuid  TEXT NOT NULL,
  kind  TEXT NOT NULL,
  mp_id TEXT NOT NULL,
  PRIMARY KEY(uuid)
);
