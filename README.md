# crag-sight

Private. Photo-based wall and climb identification for [Crag Atlas](https://github.com/perryqh/crag-map).

A climber photographs a wall or boulder. The app uploads the photo with its GPS fix, and crag-sight sends back the same photo annotated with the climbs on it: names plus a line for each route.

## What lives here

- **Reference photos** captured in crag-map's Edit Mode, with their GPS, heading, shot type and climb tags.
- **Desk annotation tool** for drawing each climb's line on reference photos.
- **Index build:** global descriptors and local features for every reference photo.
- **Matcher:** GPS prior, global shortlist, geometric verification, then projecting route lines onto the climber's photo.
- **Server API:** photo in, annotated photo and ranked walls and climbs out. Abstains with a top-3 list when it can't verify a wall.
- **Accuracy eval:** held-out test photos split by visit; precision when answering versus answer rate.

## What doesn't

- The app (crag-map, open source).
- Public data: climbs, trails, approaches and basemaps (crag-pack, open source).

## Layout

| Path | What |
| --- | --- |
| `crates/topo` | Route-line sidecar format, validation, photo facts (EXIF orientation, hash, GPS), climb lookup in a crag-pack `pack.db` |
| `crates/cli` | The `crag-sight` command: `check` and `desk` |
| `crates/cli/web` | The desk tool's browser page (pointer input and drawing only; everything else is in Rust) |
| `docs/annotation-format.md` | The sidecar format and what the check enforces |

## Drawing route lines

On the Mac, with the field photos and a crag-pack pack:

```sh
cargo run --release -- desk ~/Software/crag-map-field/2026-12-02 \
  --annotations annotations --pack path/to/pack.db
# open http://127.0.0.1:8787/
```

Pick a photo on the left and a climb on the right, then click up the route from its start. Climbs Edit Mode tagged on the photo are listed first, left to right. Press Keys in the tool for the shortcuts. Save writes `annotations/<photo-id>.json` only when it passes the check.

Without `--pack` the tool still works, but the climb list is limited to the photo's Edit Mode tags and climb IDs aren't checked against OpenBeta.

## Checking sidecars

```sh
cargo run -- check annotations --photos ~/Software/crag-map-field/2026-12-02 --pack path/to/pack.db
```

Exits 1 on any error. `--json` prints machine-readable results.

## Design docs

- Wall identification: https://claude.ai/artifact/BRaSAdQeDz6VxkFpTaSndd
- Route-line annotation and transfer: https://claude.ai/artifact/Hszg9bJQ1pmopRAGyLjN4o
