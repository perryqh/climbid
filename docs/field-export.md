# Field export format

The web capture page (`/capture`) writes this `inventory.json` format into the
server's captures folder (`crates/server/src/capture.rs`), and the server and
desk read it (`crates/topo/src/folder.rs`). It began as the retired Android
app's Edit Mode export (`field_export.zip`); this repo is now its source.

- JSON Schema: [`contracts/field-export-inventory-v1.schema.json`](../contracts/field-export-inventory-v1.schema.json)
- Example: [`contracts/examples/field-export-inventory.json`](../contracts/examples/field-export-inventory.json)

## Zip layout

```text
field_export.zip
├── inventory.json         the manifest (this page); always present
├── photos/
│   └── <fileName>.jpg     one file per photo listed in inventory.json
├── photo_overrides.json   legacy, present when there are photos
└── pin_overrides.json     legacy, present when there are pins
```

`inventory.json` is the file to read. It lists every photo in the zip and
every captured pin. `photo_overrides.json` and `pin_overrides.json` predate it.
They stay, unchanged, for `merge_photo_overrides.py` and
`merge_pin_overrides.py`, and new readers should ignore them.

Photo files are the camera app's JPEGs, unmodified: full resolution, EXIF
intact (including the camera's own GPS tags and Orientation).

## `inventory.json`

```json
{
  "format": "climbid/field-export",
  "formatVersion": 1,
  "exportedAtMillis": 1796260000000,
  "exportedAt": "2026-12-03T01:06:40Z",
  "appVersion": "0.1-spike",
  "headingReference": "magnetic",
  "photos": [ … ],
  "pins": [ … ]
}
```

| Field | Type | Meaning |
| --- | --- | --- |
| `format` | string | Always `climbid/field-export`. Exports made before the app was renamed (2026-12-03) say `crag-map/field-export` and are otherwise the same, so readers should accept both |
| `formatVersion` | integer | `1` for this page. See [Versioning](#versioning) |
| `exportedAtMillis`, `exportedAt` | integer, string | When Export was tapped: Unix ms, and the same instant as ISO 8601 UTC (`…Z`) |
| `appVersion` | string | The app's `versionName` |
| `headingReference` | string | What 0° means for every `headingDegrees` in the file: `magnetic` (magnetic north) or `true` (true north) |
| `photos` | array | Captured photos, oldest first |
| `pins` | array | Captured GPS pins, oldest first |

### Photo

| Field | Type | Meaning |
| --- | --- | --- |
| `fileName` | string | File name, unique within the export |
| `localPath` | string | Path inside the zip: always `photos/<fileName>` |
| `capturedAtMillis`, `capturedAt` | integer, string | When the camera was opened for this photo |
| `lat`, `lng` | number or null | Phone GPS fix at capture, WGS84 degrees |
| `accuracyMeters` | number or null | That fix's horizontal accuracy (68%) |
| `fixAgeMillis` | integer or null | How old the fix was at capture. Treat fixes older than 20 s as suspect |
| `headingDegrees` | number or null | Compass heading the phone faced, 0–360, clockwise from north (see `headingReference`) |
| `pitchDegrees` | number or null | Optional (web capture since 2026-12-08). The phone's front-to-back tilt, DeviceOrientation `beta`, -180 to 180: 90 is upright and facing the horizon in portrait, more than 90 is looking up. Missing or null with no reading |
| `rollDegrees` | number or null | Optional, as `pitchDegrees`. Side-to-side tilt, DeviceOrientation `gamma`, -90 to 90. In landscape this, not `pitchDegrees`, says how far up the camera points |
| `shotType` | string or null | `wide`, `base`, `up` (looking up), or `test` (taken the way a climber would, kept for checking matching) |
| `targets` | array | What the photo shows: `{uuid, type, name}` with `type` `area` or `climb` |

Every field is always present except `pitchDegrees` and `rollDegrees`, which
were added later (a new optional field doesn't change `formatVersion`). Photos taken before the app recorded location
(Room schema v6) have `null` for `lat` through `shotType`.

`targets` are OpenBeta UUIDs from the pack's `area` and `climb` tables, in the
order they were tagged. A photo usually has one `area` (the wall) and the
climbs visible in it, which can include climbs on neighbouring walls. It can
also have none yet.

### Pin

| Field | Type | Meaning |
| --- | --- | --- |
| `uuid`, `type`, `name` | string | The area or climb the pin replaces the location of |
| `lat`, `lng` | number | The captured location, WGS84 degrees |
| `capturedAtMillis`, `capturedAt` | integer, string | When "set pin" was tapped |
| `fixAgeMillis` | integer | How old the GPS fix was |
| `headingDegrees` | number or null | Compass heading, null for `top` captures or with no reading |
| `stance` | string | `base` (foot of the wall) or `top` (clifftop) |

## Versioning

`formatVersion` goes up when a change could break a reader: removing or
renaming a field, changing its type, or changing what a value means. Adding a
new optional field does not change it, so readers must ignore fields they
don't know. Readers should refuse a `formatVersion` they don't know, with a
message that names it.

Switching the compass from magnetic to true north changes
`headingReference`, not `formatVersion`. Readers that use the heading must
read `headingReference`.

## Known limits

- The heading comes from the rotation sensor read once when the camera opens,
  relative to magnetic north. It is most reliable with the phone held flat;
  with the phone upright to take a photo it can be off. Treat it as a hint.
- The web capture page reads heading, pitch and roll from the last reading
  before the camera app covered the page, which is roughly when the shutter
  was ready. Steep looking-up shots squash the tops of carried lines; the tilt
  is kept so a later fix can correct for it.
- Phone GPS under the East Bluff cliffs is often off by tens of meters, and
  sometimes by kilometers. Use `accuracyMeters` and `fixAgeMillis`, and don't
  rely on the location alone.

## Changing the format

Change `FieldExport.kt`, this page, the schema and the example in the same
pull request. `FieldExportTest` checks the writer's output equals the
example, and `tools/test_contracts.py` checks the example against the schema
and the version constants against each other.

Before 2026-12-03 there was no `inventory.json` in the zip. Desk tooling built
one by hand from the app's database with the same `localPath`, `capturedAt`
and `targets` fields, but no `format` or `formatVersion`. Readers may accept
that shape as version 0.
