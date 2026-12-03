# AGENTS.md: climbid-engine

Private, closed source. Read this before writing code. It applies to every agent and every human.

## The three repos

| Repo | Visibility | Holds |
| --- | --- | --- |
| [climbid-data](https://github.com/perryqh/climbid-data) | Public | Open data pipeline: OpenBeta climbs, OSM trails, approaches, PMTiles basemaps, `pack.db` |
| [climbid](https://github.com/perryqh/climbid) | Public | The Android app (ClimbID): map, search, Edit Mode capture, the identify screen |
| climbid-engine | Private | Photo wall identification: reference photos, route-line tool, index, matcher, server, accuracy eval |

The test for any piece of code: if someone could use it to rebuild photo wall identification, it belongs in climbid-engine, not here.

The repos meet only at three interfaces, and never share code:

- `pack.db`, `*.pmtiles`, `manifest.json`: written by climbid-data, read by climbid and climbid-engine. Format: `climbid-data/docs/pack-format.md`; tables pinned here as `contracts/pack-v1.sql`. `crates/topo/src/pack.rs` refuses a `schema_version` it doesn't know.
- `field_export.zip`: written by climbid Edit Mode, read by climbid-engine (its `inventory.json`, in `crates/topo/src/folder.rs`). Format: `climbid/docs/field-export.md`; schema and example pinned here as `contracts/field-export-inventory-v1.schema.json` and `contracts/examples/field-export-inventory.json`.
- Identify API v1: served by climbid-engine, called by climbid. Contract: `climbid/docs/api/identify-v1.yaml`, pinned here as `contracts/identify-v1.yaml`.

The public repo is always the source of a contract; `contracts/` holds byte-identical copies. `scripts/check_contracts.sh` reports any copy that differs from main upstream, and `--update` refreshes them. Tests read only the pinned copies, so CI never depends on the network.

## Belongs in climbid-engine

- Reference photo store and ingest of `field_export.zip`.
- The desk tool for drawing each climb's line on reference photos.
- Index build: global descriptors and local features.
- Matcher: GPS prior, shortlist, geometric verification, route-line projection, rendering the annotated photo.
- The identify server and its deploy config (DigitalOcean).
- Accuracy eval: held-out photos split by visit, the eval command, results.
- The opt-in consent log. Uploaded photos are not kept unless the climber opts in.

## Does not belong in climbid-engine

- App code or pipeline code. Fix those in climbid or climbid-data.
- Copies of climbid or climbid-data source. Read their published outputs (`pack.db`, `field_export.zip`) instead.

## If you're about to...

- ...change the identify API: change `climbid/docs/api/identify-v1.yaml` first, then update the pinned copy here (`contracts/identify-v1.yaml`). Tests check the server against it.
- ...read a new field from `inventory.json` or `pack.db`: it must be in the published contract first. If it isn't, change climbid or climbid-data, then `scripts/check_contracts.sh --update`.
- ...handle a new pack `schema_version` or inventory `formatVersion`: pin the new contract file, then add the version to `SUPPORTED_PACK_SCHEMA_VERSIONS` (pack.rs) or `INVENTORY_FORMAT_VERSIONS` (folder.rs).
- ...make this repo public, or publish a package from it: don't. Ask Perry.
- ...store a user's uploaded photo: only with the consent flag set on that request.
