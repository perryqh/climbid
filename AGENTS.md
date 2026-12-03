# AGENTS.md: crag-sight

Private, closed source. Read this before writing code. It applies to every agent and every human.

## The three repos

| Repo | Visibility | Holds |
| --- | --- | --- |
| [crag-pack](https://github.com/perryqh/crag-pack) | Public | Open data pipeline: OpenBeta climbs, OSM trails, approaches, PMTiles basemaps, `pack.db` |
| [crag-map](https://github.com/perryqh/crag-map) | Public | The Android app (Crag Atlas): map, search, Edit Mode capture, the identify screen |
| crag-sight | Private | Photo wall identification: reference photos, route-line tool, index, matcher, server, accuracy eval |

The test for any piece of code: if someone could use it to rebuild photo wall identification, it belongs in crag-sight, not here.

The repos meet only at three interfaces, and never share code:

- `pack.db`, `*.pmtiles`, `manifest.json`: written by crag-pack, read by crag-map and crag-sight. Format: `crag-pack/docs/pack-format.md`; tables pinned here as `contracts/pack-v1.sql`. `crates/topo/src/pack.rs` refuses a `schema_version` it doesn't know.
- `field_export.zip`: written by crag-map Edit Mode, read by crag-sight (its `inventory.json`, in `crates/topo/src/folder.rs`). Format: `crag-map/docs/field-export.md`; schema and example pinned here as `contracts/field-export-inventory-v1.schema.json` and `contracts/examples/field-export-inventory.json`.
- Identify API v1: served by crag-sight, called by crag-map. Contract: `crag-map/docs/api/identify-v1.yaml`, pinned here as `contracts/identify-v1.yaml`.

The public repo is always the source of a contract; `contracts/` holds byte-identical copies. `scripts/check_contracts.sh` reports any copy that differs from main upstream, and `--update` refreshes them. Tests read only the pinned copies, so CI never depends on the network.

## Belongs in crag-sight

- Reference photo store and ingest of `field_export.zip`.
- The desk tool for drawing each climb's line on reference photos.
- Index build: global descriptors and local features.
- Matcher: GPS prior, shortlist, geometric verification, route-line projection, rendering the annotated photo.
- The identify server and its deploy config (DigitalOcean).
- Accuracy eval: held-out photos split by visit, the eval command, results.
- The opt-in consent log. Uploaded photos are not kept unless the climber opts in.

## Does not belong in crag-sight

- App code or pipeline code. Fix those in crag-map or crag-pack.
- Copies of crag-map or crag-pack source. Read their published outputs (`pack.db`, `field_export.zip`) instead.

## If you're about to...

- ...change the identify API: change `crag-map/docs/api/identify-v1.yaml` first, then update the pinned copy here (`contracts/identify-v1.yaml`). Tests check the server against it.
- ...read a new field from `inventory.json` or `pack.db`: it must be in the published contract first. If it isn't, change crag-map or crag-pack, then `scripts/check_contracts.sh --update`.
- ...handle a new pack `schema_version` or inventory `formatVersion`: pin the new contract file, then add the version to `SUPPORTED_PACK_SCHEMA_VERSIONS` (pack.rs) or `INVENTORY_FORMAT_VERSIONS` (folder.rs).
- ...make this repo public, or publish a package from it: don't. Ask Perry.
- ...store a user's uploaded photo: only with the consent flag set on that request.
