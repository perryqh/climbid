-- pack.db schema, version 2.
--
-- This is the published contract for pack.db. climbid-data writes exactly these
-- tables (crates/climbid-data-core/tests/schema_contract.rs checks it), and
-- consumers pin a copy of this file and test their queries against it.
--
-- pack_meta holds key/value rows. Every pack.db has:
--   schema_version   this file's version, as text ("2")
--   root_uuid        the OpenBeta area the pack was built from
--   max_depth        deepest area depth below the root
--
-- Version 2 removed version 1's trail_nodes, trail_edges, pois and approaches
-- tables (and the basemaps beside pack.db). The tables below are unchanged.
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

CREATE VIRTUAL TABLE climb_fts USING fts4(name, yds_grade, content='climb');

CREATE TABLE pack_meta (
  key   TEXT NOT NULL,
  value TEXT,
  PRIMARY KEY(key)
);
