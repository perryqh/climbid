# Route-line sidecars: `climbid-engine/topo@1`

One JSON file per reference photo, named `<photo-id>.json`, where the photo id is the photo's file name without its extension. Sidecars are small and live in git. Photos don't: they go in DigitalOcean Spaces, tied to their sidecar by `photo.sha256`.

Design: [route-line annotation and transfer](https://claude.ai/artifact/Hszg9bJQ1pmopRAGyLjN4o). Types: `crates/topo/src/format.rs`. Checks: `crates/topo/src/validate.rs`.

```json
{
  "schema": "climbid-engine/topo@1",
  "photo": {
    "id": "14bc4302-1de9-56a9-b96d-b137449d2373_1796228894921",
    "sha256": "14193d7e…",
    "width": 3064,
    "height": 4080,
    "captured_at": "2026-12-02T16:28:42.346000+00:00",
    "gps": [43.41363, -89.71238],
    "area_uuid": "858b1c8e-15db-57f8-b6ab-e27bb6f121e7",
    "role": "reference"
  },
  "rock_mask": [[0.05, 0.12], [0.96, 0.10], [0.98, 0.91], [0.03, 0.93]],
  "lines": [
    {
      "climb_uuid": "b55daea0-7532-59e8-85eb-c4b1c1c28387",
      "climb_name": "Dyslexia",
      "points": [[0.43024, 0.86702], [0.45814, 0.65869], [0.5, 0.45035], [0.5279, 0.24202]],
      "hidden": [[2, 3]],
      "start": "ground",
      "end": "anchor",
      "markers": [{"kind": "anchor", "at": [0.5279, 0.24202]}],
      "note": "optional"
    }
  ],
  "updated_at": "2026-12-03T02:05:00Z"
}
```

## Coordinates

Every point is `[x, y]` as fractions (0 to 1) of the photo **as shown upright**, origin top left. The Pixel stores photos sideways with EXIF orientation 6 (4080 x 3064 on disk, 3064 x 4080 upright), so `photo.width` and `photo.height` are the upright size and the check rejects the sideways size.

## Fields

| Field | Meaning |
| --- | --- |
| `photo.id` | File name without extension. Must match the sidecar's file name |
| `photo.sha256` | Hash of the photo bytes. The desk tool fills it on save; the check compares it when given `--photos` |
| `photo.area_uuid` | OpenBeta area from the photo's Edit Mode tags, or the area of its first tagged climb |
| `photo.role` | `reference` (indexed, lines are projected from it) or `test` (held out; its lines score the matcher) |
| `rock_mask` | Optional polygon around the rock, 3+ points. The index builder keeps only features inside it |
| `lines[].climb_uuid` | OpenBeta climb UUID (climbid-data `climb.uuid`), or `local:<slug>` for a climb OpenBeta doesn't list yet. One line per climb per photo |
| `lines[].climb_name` | Name when drawn, for people reading the file. Never used for joins |
| `lines[].points` | Clicked control points, start first, at least 1. Renderers smooth them. One point alone is a [start only](#start-only-lines) |
| `lines[].hidden` | Point-index ranges `[a, b]` whose segments are out of view (behind an arete, over a roof). Drawn dashed |
| `lines[].start` | `ground`, `ledge` or `shared` (starts from another climb's line) |
| `lines[].end` | `top`, `anchor`, `lower_off` or `continues` (goes on out of the photo) |
| `lines[].markers` | `bolt`, `anchor`, `belay`, `piton` or `crux`, each at a point. Multi-pitch climbs are one line with `belay` markers |

## Start-only lines

A line with exactly one point is a **start only**: where the climb starts, tapped on the capture page right after the photo, while the route sign or chalk is in view. The desk shows it as a numbered dot, and drawing that climb carries on upward from it.

Nothing draws, matches, scores or spreads a start-only line: identify, the index, coverage, line spreading and evals all use lines with 2 or more points only, and a photo whose lines are all start-only is not a reference yet. A start-only line has no `hidden` ranges (there is no segment to hide). It still counts as that climb's one line on the photo, so drawing the climb replaces it.

Allowing one point relaxed an old check (2 or more) without changing what any valid file meant, so the schema stays `topo@1`. A build from before 2026-12-08 (say, after a rollback) marks a photo holding a start-only line invalid on the desk and refuses to save it until that start is drawn or deleted. Matching is unaffected, since it never checked sidecars.

## Checks

`climbid-engine check <annotations.db or folder> [--photos <folder>] [--pack <pack.db>]` exits 1 on any error.

Errors: wrong schema, id not matching the photo it is stored under (the file name, in a folder), coordinates outside 0 to 1, a line with no points, a point repeating the one before, bad or overlapping `hidden` ranges, a malformed climb id, two lines for one climb, a size that isn't the upright photo size, a hash that doesn't match the photo, and (with `--pack`) a climb UUID the pack doesn't have.

Warnings: `local:` climbs, a climb the pack now names differently, a climb outside the photo's area, a sidecar whose photo isn't in `--photos`.
