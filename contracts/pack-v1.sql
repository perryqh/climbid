-- pack.db schema, version 1.
--
-- This is the published contract for pack.db. climbid-data writes exactly these
-- tables (crates/climbid-data-core/tests/schema_contract.rs checks it), and
-- consumers pin a copy of this file and test their queries against it.
--
-- pack_meta holds key/value rows. Every pack.db has:
--   schema_version   this file's version, as text ("1")
--   root_uuid        the OpenBeta area the pack was built from
--   max_depth        deepest area depth below the root
-- and, once approaches are added:
--   osm_attribution  "(c) OpenStreetMap contributors, ODbL 1.0"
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

CREATE TABLE trail_nodes (
  id          INTEGER NOT NULL PRIMARY KEY,
  osm_node_id INTEGER NOT NULL,
  lat         REAL NOT NULL,
  lng         REAL NOT NULL,
  ele_m       REAL
);

CREATE TABLE trail_edges (
  id          INTEGER NOT NULL PRIMARY KEY,
  from_node   INTEGER NOT NULL,
  to_node     INTEGER NOT NULL,
  osm_way_id  INTEGER NOT NULL,
  highway     TEXT NOT NULL,
  sac_scale   TEXT,
  surface     TEXT,
  length_m    REAL NOT NULL,
  gain_m      REAL NOT NULL,
  loss_m      REAL NOT NULL,
  time_fwd_s  REAL NOT NULL,
  time_rev_s  REAL NOT NULL,
  geometry    TEXT NOT NULL
);

CREATE TABLE pois (
  id       INTEGER NOT NULL PRIMARY KEY,
  kind     TEXT NOT NULL,
  name     TEXT,
  lat      REAL NOT NULL,
  lng      REAL NOT NULL,
  osm_type TEXT NOT NULL,
  osm_id   INTEGER NOT NULL
);

CREATE TABLE approaches (
  area_uuid   TEXT NOT NULL,
  rank        INTEGER NOT NULL,
  status      TEXT NOT NULL,
  poi_id      INTEGER,
  length_m    REAL,
  off_trail_m REAL,
  gain_m      REAL,
  loss_m      REAL,
  est_minutes REAL,
  geometry    TEXT,
  PRIMARY KEY(area_uuid, rank)
);
