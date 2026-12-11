# AGENTS.md: climbid

Public, source available (PolyForm Noncommercial 1.0.0, `LICENSE.md`). Read this before writing code. It applies to every agent and every human.

## Goals first

Read [`docs/GOALS.md`](docs/GOALS.md) before proposing or building a feature. If it doesn't serve a goal there, or it's on the non-goals list, ask Perry before building it. A decision that changes the goals changes that page in the same PR.

## The repos

| Repo | Visibility | Holds |
| --- | --- | --- |
| climbid (this repo; was climbid-engine until 2026-12-04) | Public (PolyForm Noncommercial) | ClimbID itself: the web app at climbid.app (identify, capture, desk), reference photos, route-line tool, index, matcher, server, accuracy eval |
| [climbid-data](https://github.com/perryqh/climbid-data) | Public | Open data pipeline: OpenBeta areas and climbs in `pack.db` |


Contracts:

- `pack.db`: written by climbid-data, read here. Format: `climbid-data/docs/pack-format.md`; tables pinned here as `contracts/pack-v3.sql` (current) and `contracts/pack-v2.sql` (still accepted), byte-identical copies. `crates/topo/src/pack.rs` refuses a `schema_version` it doesn't know. `scripts/check_contracts.sh` reports a copy that differs from climbid-data's main, and `--update` refreshes it.
- Identify API (`/v1/identify`, for scripts and evals; contract 2.3.0): `contracts/identify-v1.yaml`. Owned here. Tests check the server against it.
- Field export `inventory.json`: written by the web capture page (and, before it, the old app), read by `crates/topo/src/folder.rs`. Format: `docs/field-export.md`; schema and example in `contracts/`. Owned here now.

## Belongs in climbid

- The web app: pages, scripts, service worker, manifest (`crates/server/web`).
- Reference photo store, web capture, and ingest of `field_export.zip`.
- The desk tool for drawing each climb's line on reference photos.
- Index build: global descriptors and local features.
- Matcher: GPS prior, shortlist, geometric verification, route-line projection, rendering the annotated photo.
- The identify server and its deploy config (DigitalOcean).
- Accuracy eval: held-out photos split by visit, the eval command, results.
- The opt-in consent log. Uploaded photos are not kept unless the climber opts in.
- The operator MCP server (`crates/mcp`, `climbid-engine mcp`) for Perry and crag admins: it calls the matcher and stores in process, never the HTTP API (docs/mcp.md).

## Does not belong in climbid

- Pipeline code. Fix that in climbid-data and read its published `pack.db`.
- New work on the Android app.

## If you're about to...

- ...change the identify API or the field export format: change `contracts/` (and `docs/field-export.md`) in the same PR. Tests check the server against them.
- ...read a new field from `pack.db`: it must be in climbid-data's published schema first. Change climbid-data, then `scripts/check_contracts.sh --update`.
- ...handle a new pack `schema_version` or inventory `formatVersion`: pin the new contract file, then add the version to `SUPPORTED_PACK_SCHEMA_VERSIONS` (pack.rs) or `INVENTORY_FORMAT_VERSIONS` (folder.rs).
- ...publish a package from this repo: don't. Ask Perry.
- ...commit data: don't. Photos, databases, annotation exports, anything a climber sent, keys, tokens and server addresses stay on the server, its backups, or GitHub secrets. Use example values in docs (`203.0.113.10`, `you@example.com`).
- ...add or change a workflow: GitHub-hosted runners only (`runs-on: ubuntu-24.04`). Never a self-hosted runner: anyone's pull request could run code on it. Secrets only in jobs that never run for pull requests.
- ...store a user's uploaded photo: only with the consent flag set on that request.
