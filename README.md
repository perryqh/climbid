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

Design doc: https://claude.ai/artifact/BRaSAdQeDz6VxkFpTaSndd
