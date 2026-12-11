//! The route-line geometry of `climbid-engine-lines` for the browser (issue 166).
//!
//! Built with `scripts/build_lines_wasm.sh` into `crates/server/web/app/` (the
//! module and its glue are checked in; CI rebuilds them and fails if they
//! differ). The web app loads it through `web/app/lines.js`. It is a separate,
//! small (about 480 KB) module so pages that only handle lines don't load the
//! extraction model. It also outlines the desk's rock pieces (issue 183) and
//! holds the climb catalogue Field Mode and Coverage list from (issue 181)
//! and the desk's save checks (issue 182).
//!
//! The desk's Follow tool builds an [`EdgeMap`] from the photo's pixels in a
//! worker (`web/app/trace-worker.js`, issue 165) and traces each new segment
//! there, so it needn't ask the server.
//!
//! Numbers cross as flat arrays, which wasm-bindgen passes without extra
//! dependencies: points as `[x0, y0, x1, y1, ...]`.

use climbid_engine_lines::{Pt, carry, mask, share, trace};
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::pack::{ClimbRow, Listing, Pack};
use climbid_engine_topo::validate::{self, Issue, Level};
use wasm_bindgen::prelude::*;

/// The editable line for a dense one (`climbid_engine_lines::editable`).
///
/// `points` is `[x0, y0, x1, y1, ...]` in photo fractions; `hidden[i]` is 1
/// when the segment after point `i` is hidden. Gives `[n, x0, y0, ..., a0, b0,
/// ...]`: the number of points, the points, then the hidden ranges as index
/// pairs. Empty when fewer than two points lie inside the photo.
#[wasm_bindgen]
#[must_use]
pub fn editable(points: &[f64], hidden: &[u8]) -> Vec<f64> {
    let pts: &[Pt] = points.as_chunks::<2>().0;
    let hidden: Vec<bool> = hidden.iter().map(|&h| h != 0).collect();
    let Some(e) = climbid_engine_lines::editable(pts, &hidden) else {
        return Vec::new();
    };
    #[allow(clippy::cast_precision_loss)] // point counts are far below 2^52
    let mut out = vec![e.points.len() as f64];
    out.extend(e.points.iter().flatten());
    #[allow(clippy::cast_precision_loss)]
    out.extend(e.hidden.iter().flatten().map(|&i| i as f64));
    out
}

/// The share image's layout (`climbid_engine_lines::share`), built a climb at
/// a time: `new ShareScene(width, height, area)`, `climb(...)` for each climb in
/// the answer's order, then `json()`.
#[wasm_bindgen]
pub struct ShareScene {
    width: f64,
    height: f64,
    area: String,
    climbs: Vec<share::Climb>,
}

#[wasm_bindgen]
impl ShareScene {
    /// For a `width` x `height` photo of `area` (empty when the answer names no wall).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(width: f64, height: f64, area: String) -> Self {
        Self {
            width,
            height,
            area,
            climbs: Vec::new(),
        }
    }

    /// The next climb: its legend `label`, its `color`, its line as
    /// `[x0, y0, x1, y1, ...]` in photo fractions (empty for none), and whether
    /// the line is approximate.
    pub fn climb(&mut self, label: String, color: String, points: &[f64], dashed: bool) {
        let points = points.as_chunks::<2>().0.to_vec();
        self.climbs.push(share::Climb {
            label,
            color,
            points,
            dashed,
        });
    }

    /// The scene as JSON (`climbid_engine_lines::share::Scene::to_json`).
    #[must_use]
    pub fn json(&self) -> String {
        let area = Some(self.area.as_str()).filter(|a| !a.is_empty());
        share::scene(self.width, self.height, area, &self.climbs).to_json()
    }
}

/// A photo's crack and edge map, for tracing desk segments along the rock
/// (`climbid_engine_lines::trace::EdgeMap`): `new EdgeMap(width, height, rgba)`
/// with a canvas's pixels at working size, then `trace(...)` per segment.
#[wasm_bindgen]
pub struct EdgeMap(trace::EdgeMap);

#[wasm_bindgen]
impl EdgeMap {
    /// Builds the map of a `width` x `height` image from its RGBA pixels.
    ///
    /// # Errors
    ///
    /// When the image is empty or `rgba` doesn't hold `width * height * 4` bytes.
    #[wasm_bindgen(constructor)]
    pub fn new(width: usize, height: usize, rgba: &[u8]) -> Result<EdgeMap, String> {
        if width == 0
            || height == 0
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(rgba.len())
        {
            return Err("the pixels must be width x height RGBA".into());
        }
        Ok(Self(trace::EdgeMap::from_rgba(width, height, rgba)))
    }

    /// Traces the segment from `(fx, fy)` to `(tx, ty)`, in photo fractions.
    /// Gives `[followed, x0, y0, x1, y1, ...]`: 1 when the segment follows a
    /// crack or edge (0 when it stays straight, and the points are just the
    /// two ends), then the points, ends exactly as given (after clamping to 0-1).
    #[must_use]
    pub fn trace(&self, fx: f64, fy: f64, tx: f64, ty: f64) -> Vec<f64> {
        let t = self.0.trace([fx, fy], [tx, ty]);
        let mut out = vec![f64::from(u8::from(t.followed))];
        out.extend(t.points.iter().flatten());
        out
    }
}

/// A photo's rock pieces (`climbid_engine_lines::mask`), added a piece at a
/// time: `new RockPieces(width, height)`, `piece(points, ringLengths)` for each
/// piece in the server's order, then `at(u, v)` for the piece a tap means and
/// `mask(rock)` for the rock mask of the pieces flagged rock.
#[wasm_bindgen]
pub struct RockPieces {
    width: u32,
    height: u32,
    pieces: Vec<Vec<Vec<Pt>>>,
}

#[wasm_bindgen]
impl RockPieces {
    /// For the `width` x `height` image the pieces were made on (any scale).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pieces: Vec::new(),
        }
    }

    /// The next piece: its rings' points one after another as `[x0, y0, x1, y1,
    /// ...]` in photo fractions, and how many points each ring has. Points past
    /// the rings' lengths are ignored.
    pub fn piece(&mut self, points: &[f64], ring_lengths: &[u32]) {
        let mut pts = points.as_chunks::<2>().0.iter().copied();
        let rings = ring_lengths
            .iter()
            .map(|&n| pts.by_ref().take(n as usize).collect())
            .collect();
        self.pieces.push(rings);
    }

    /// The index of the piece a tap at `(u, v)` (photo fractions) means: the
    /// smallest holding it. -1 when none does.
    #[must_use]
    pub fn at(&self, u: f64, v: f64) -> i32 {
        mask::piece_at(self.pieces.iter().map(Vec::as_slice), [u, v]).map_or(-1, |i| i as i32)
    }

    /// The rock mask of the pieces whose `rock` flag is 1 (missing flags count
    /// as 0): `[kept, x0, y0, x1, y1, ...]`, or empty when nothing chosen is big
    /// enough to outline.
    #[must_use]
    pub fn mask(&self, rock: &[u8]) -> Vec<f64> {
        let chosen = self
            .pieces
            .iter()
            .zip(rock)
            .filter(|(_, r)| **r != 0)
            .map(|(p, _)| p.as_slice());
        let Some(m) = mask::from_pieces(self.width, self.height, chosen) else {
            return Vec::new();
        };
        let mut out = vec![m.kept];
        out.extend(m.points.iter().flatten());
        out
    }
}

/// Great-circle metres between two GPS points (`climbid_engine_topo::geo::metres`).
#[wasm_bindgen]
#[must_use]
pub fn metres(lat_a: f64, lng_a: f64, lat_b: f64, lng_b: f64) -> f64 {
    climbid_engine_topo::geo::metres([lat_a, lng_a], [lat_b, lng_b])
}

/// What a photo's EXIF says (`climbid_engine_topo::exif::read`, issue 185), the
/// reader the server uses: JSON `{"orientation", "gps": [lat, lng] | null,
/// "taken_at": {year, month, day, hour, minute, second, millis,
/// offset_minutes} | null}`. Give it the start of the file; EXIF sits in the
/// first 64 KB of a JPEG.
#[wasm_bindgen]
#[must_use]
pub fn exif(bytes: &[u8]) -> String {
    serde_json::to_string(&climbid_engine_topo::exif::read(bytes)).unwrap_or_default()
}

/// The climb catalogue (`climbid_engine_topo::pack`, issue 181), built from the
/// listing `/desk/api/climbs/all` sends: the same searches and lists the server
/// gives, for a phone with no signal. Answers are JSON.
#[wasm_bindgen]
pub struct Catalog {
    pack: Pack,
}

#[wasm_bindgen]
impl Catalog {
    /// From the listing's JSON. Throws on JSON that isn't a listing.
    #[wasm_bindgen(constructor)]
    pub fn new(listing: &str) -> Result<Catalog, JsError> {
        let l: Listing = serde_json::from_str(listing)?;
        Ok(Self {
            pack: Pack::from_listing(l),
        })
    }

    /// How many climbs it holds.
    #[must_use]
    pub fn climbs(&self) -> usize {
        self.pack.climbs.len()
    }

    /// Climbs whose name holds `query` (case ignored), by name, at most `limit`:
    /// `[ClimbRow]`, as the desk's search answers.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> String {
        rows(self.pack.search(query, limit))
    }

    /// The walls (areas holding climbs) within `reach_m` of the point, nearest
    /// first, at most `max`: `[{uuid, name, distance_m}]`.
    #[must_use]
    pub fn walls_near(&self, lat: f64, lng: f64, reach_m: f64, max: usize) -> String {
        json(&self.pack.walls_near([lat, lng], reach_m, max))
    }

    /// The climbs of one area itself, left to right: `[ClimbRow]`.
    #[must_use]
    pub fn climbs_in(&self, area: &str) -> String {
        rows(self.pack.climbs_in(area))
    }

    /// Tagged climbs in the order pages list them (known ones left to right,
    /// then the rest as tagged). `tags` is JSON `[[uuid, name], ...]`; gives
    /// `[ClimbRow]`, or `[]` for JSON that isn't such a list.
    #[must_use]
    pub fn tagged_order(&self, tags: &str) -> String {
        let tags: Vec<(String, String)> = serde_json::from_str(tags).unwrap_or_default();
        json(&self.pack.tagged_order(&tags))
    }

    /// The climbs to offer for a photo (the suggest page's `api/near`): `area`
    /// may be empty, `lat`/`lng` NaN when unknown, `on` the climbs already on
    /// the photo, comma separated.
    #[must_use]
    pub fn near(&self, area: &str, lat: f64, lng: f64, on: &str) -> String {
        let area = Some(area).filter(|a| !a.is_empty());
        let gps = Some([lat, lng])
            .filter(|[a, b]| (-90.0..=90.0).contains(a) && (-180.0..=180.0).contains(b));
        let on: Vec<String> = on
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect();
        json(&self.pack.photo_climbs(area, gps, &on))
    }
}

/// The desk's save checks (`climbid_engine_topo::validate`, issue 182): the
/// checks the server runs on Save, run on each edit so problems show while
/// drawing. Checked against the pack in the listing `/desk/api/climbs/all`
/// sends, when the server has one; the server's checks against the photo file
/// itself (size, hash) still happen on Save.
#[wasm_bindgen]
pub struct Checker {
    pack: Option<Pack>,
}

#[wasm_bindgen]
impl Checker {
    /// From the listing's JSON, or empty for none. A listing with no areas is
    /// what a server without a pack sends (climbs tagged in the folder), and the
    /// server doesn't check climbs then, so neither does this.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(listing: &str) -> Checker {
        let pack = serde_json::from_str::<Listing>(listing)
            .ok()
            .filter(|l| !l.areas.is_empty())
            .map(Pack::from_listing);
        Self { pack }
    }

    /// Whether climbs are checked against a pack.
    #[must_use]
    pub fn has_pack(&self) -> bool {
        self.pack.is_some()
    }

    /// The issues in a sidecar's JSON, saved as photo `photo_id`:
    /// `[{level, at, message}]`, errors first as the server lists them. JSON
    /// that isn't a sidecar is one error at `(sidecar)`.
    #[must_use]
    pub fn check(&self, sidecar: &str, photo_id: &str) -> String {
        // The server stamps `updated_at` on save; a draft may not have one yet.
        let parsed = serde_json::from_str::<serde_json::Value>(sidecar).and_then(|mut v| {
            if let Some(o) = v.as_object_mut() {
                o.entry("updated_at").or_insert_with(|| "".into());
            }
            serde_json::from_value::<Sidecar>(v)
        });
        let issues = match parsed {
            Ok(s) => validate::validate(
                &s,
                &validate::Context {
                    file_stem: Some(photo_id).filter(|p| !p.is_empty()),
                    photo: None,
                    pack: self.pack.as_ref(),
                },
            ),
            Err(e) => vec![Issue {
                level: Level::Error,
                at: "(sidecar)".into(),
                message: e.to_string(),
            }],
        };
        json(&issues)
    }
}

/// Fewest matching spots Carry by picks needs (`climbid_engine_lines::carry`).
#[wasm_bindgen]
#[must_use]
pub fn carry_min_picks() -> usize {
    carry::MIN_PICKS
}

/// Most matching spots Carry by picks takes.
#[wasm_bindgen]
#[must_use]
pub fn carry_max_picks() -> usize {
    carry::MAX_PICKS
}

/// Carry by picks (`climbid_engine_lines::carry::by_picks`, issue 184), so the
/// desk can show where lines will land while the spots are tapped:
/// `new CarryPicks(fromW, fromH, toW, toH)`, `line(points, hidden)` for each
/// line on the source photo, then `run(picks)` as often as the spots change.
#[wasm_bindgen]
pub struct CarryPicks {
    from: (f64, f64),
    to: (f64, f64),
    lines: Vec<(Vec<Pt>, Vec<[usize; 2]>)>,
}

#[wasm_bindgen]
impl CarryPicks {
    /// Between a `from_w` x `from_h` photo and a `to_w` x `to_h` one (upright pixels).
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new(from_w: f64, from_h: f64, to_w: f64, to_h: f64) -> Self {
        Self {
            from: (from_w, from_h),
            to: (to_w, to_h),
            lines: Vec::new(),
        }
    }

    /// The next line on the source photo: `[x0, y0, ...]` in photo fractions and
    /// its hidden point ranges `[a0, b0, ...]`.
    pub fn line(&mut self, points: &[f64], hidden: &[u32]) {
        let pts = points.as_chunks::<2>().0.to_vec();
        let hidden = hidden
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[a, b]| [*a as usize, *b as usize])
            .collect();
        self.lines.push((pts, hidden));
    }

    /// The lines carried by `picks` (`[fromX, fromY, toX, toY, ...]`, photo
    /// fractions): `{"lines": [{"points", "hidden"} or null per line]}`, null
    /// where a line lands off the target; or `{"refused": why}` in words, as the
    /// server says it.
    #[must_use]
    pub fn run(&self, picks: &[f64]) -> String {
        let picks: Vec<(Pt, Pt)> = picks
            .as_chunks::<4>()
            .0
            .iter()
            .map(|[a, b, c, d]| ([*a, *b], [*c, *d]))
            .collect();
        let sources: Vec<carry::Source> = self
            .lines
            .iter()
            .map(|(p, h)| carry::Source {
                points: p,
                hidden: h,
            })
            .collect();
        match carry::by_picks(&sources, self.from, self.to, &picks, carry::STEP) {
            Ok(out) => {
                let lines: Vec<serde_json::Value> = out
                    .into_iter()
                    .map(|e| {
                        e.map_or(
                            serde_json::Value::Null,
                            |e| serde_json::json!({ "points": e.points, "hidden": e.hidden }),
                        )
                    })
                    .collect();
                serde_json::json!({ "lines": lines }).to_string()
            }
            Err(why) => serde_json::json!({ "refused": why.to_string() }).to_string(),
        }
    }
}

fn rows(v: Vec<&climbid_engine_topo::pack::Climb>) -> String {
    json(&v.into_iter().map(ClimbRow::from).collect::<Vec<_>>())
}

fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn exif_of_a_photo_without_any() {
        let v: serde_json::Value = serde_json::from_str(&super::exif(b"plain bytes")).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "orientation": 1, "gps": null, "taken_at": null })
        );
    }

    use super::*;

    #[test]
    fn packs_points_then_hidden_ranges() {
        let pts: Vec<f64> = (0..=10)
            .flat_map(|i| [0.3 + 0.01 * f64::from(i), 0.9 - 0.08 * f64::from(i)])
            .collect();
        let hidden: Vec<u8> = (0..10).map(|i| u8::from(i >= 6)).collect();
        assert_eq!(
            editable(&pts, &hidden),
            vec![3.0, 0.3, 0.9, 0.36, 0.42, 0.4, 0.1, 1.0, 2.0]
        );
    }

    #[test]
    fn no_line_is_empty() {
        assert_eq!(editable(&[2.0, 2.0, 3.0, 3.0], &[0]), Vec::<f64>::new());
        assert_eq!(editable(&[], &[]), Vec::<f64>::new());
    }

    #[test]
    fn a_share_scene_is_built_a_climb_at_a_time() {
        let mut s = ShareScene::new(400.0, 300.0, String::new());
        s.climb(
            "A 5.6".into(),
            "#f97316".into(),
            &[0.2, 0.9, 0.3, 0.1],
            false,
        );
        s.climb("B".into(), "#22d3ee".into(), &[], true);
        let want = share::scene(
            400.0,
            300.0,
            None,
            &[
                share::Climb {
                    label: "A 5.6".into(),
                    color: "#f97316".into(),
                    points: vec![[0.2, 0.9], [0.3, 0.1]],
                    dashed: false,
                },
                share::Climb {
                    label: "B".into(),
                    color: "#22d3ee".into(),
                    points: vec![],
                    dashed: true,
                },
            ],
        );
        assert_eq!(s.json(), want.to_json());
    }

    #[test]
    fn an_edge_map_traces_along_a_dark_crack() {
        let (w, h) = (120, 120);
        let crack = |y: f64| 60.0 + 15.0 * (y / 20.0).sin();
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
                let v = if (x - crack(y)).abs() <= 2.0 {
                    40
                } else {
                    130 + (i * 7 % 11) as u8
                };
                [v, v, v, 255]
            })
            .collect();
        let map = EdgeMap::new(w, h, &rgba).unwrap();
        let (from, to) = (
            [crack(5.0) / 120.0, 5.0 / 120.0],
            [crack(115.0) / 120.0, 115.0 / 120.0],
        );
        let out = map.trace(from[0], from[1], to[0], to[1]);
        assert_eq!(out[0], 1.0, "{out:?}");
        assert_eq!(out[1..3], from);
        assert_eq!(out[out.len() - 2..], to);
        assert!(out.len() > 7, "bends: {out:?}");
        let straight = EdgeMap::new(4, 4, &[100; 64])
            .unwrap()
            .trace(0.1, 0.1, 0.9, 0.9);
        assert_eq!(straight, vec![0.0, 0.1, 0.1, 0.9, 0.9]);
    }

    #[test]
    fn an_edge_map_refuses_the_wrong_number_of_bytes() {
        assert!(EdgeMap::new(4, 4, &[0; 63]).is_err());
        assert!(EdgeMap::new(0, 0, &[]).is_err());
    }

    #[test]
    fn rock_pieces_answer_taps_and_masks_like_the_crate() {
        let rect = |x0: f64, y0: f64, x1: f64, y1: f64| [x0, y0, x1, y0, x1, y1, x0, y1];
        let mut p = RockPieces::new(1200, 800);
        p.piece(&rect(0.0, 0.0, 1.0, 0.3), &[4]);
        let wall: Vec<f64> = rect(0.0, 0.3, 1.0, 1.0)
            .into_iter()
            .chain(rect(0.6, 0.5, 0.8, 0.8))
            .collect();
        p.piece(&wall, &[4, 4]);
        p.piece(&rect(0.6, 0.5, 0.8, 0.8), &[4]);
        assert_eq!(p.at(0.5, 0.15), 0);
        assert_eq!(p.at(0.7, 0.65), 2, "the tree inside the wall");
        assert_eq!(p.at(0.3, 0.6), 1);
        assert_eq!(p.at(2.0, 2.0), -1);

        let out = p.mask(&[0, 1, 1]);
        let want =
            mask::from_pieces(1200, 800, [p.pieces[1].as_slice(), p.pieces[2].as_slice()]).unwrap();
        assert_eq!(out[0], want.kept);
        assert_eq!(
            &out[1..],
            want.points
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
                .as_slice()
        );
        assert_eq!(p.mask(&[0, 0, 0]), Vec::<f64>::new());
        assert_eq!(p.mask(&[]), Vec::<f64>::new(), "missing flags are not rock");
    }

    #[test]
    fn a_short_piece_keeps_the_points_it_has() {
        let mut p = RockPieces::new(100, 100);
        // Says 4 + 4 points but sends 5: the second ring gets one.
        p.piece(&[0.1, 0.1, 0.9, 0.1, 0.9, 0.9, 0.1, 0.9, 0.5, 0.5], &[4, 4]);
        assert_eq!(p.pieces[0][0].len(), 4);
        assert_eq!(p.pieces[0][1].len(), 1);
    }

    const LISTING: &str = r#"{
        "climbs": [
            {"uuid": "b", "name": "Big Flat Iron", "grade": "5.4", "left_right_index": 2, "area_uuid": "flat"},
            {"uuid": "t", "name": "The Flatiron", "grade": "5.6", "left_right_index": 1, "area_uuid": "flat"},
            {"uuid": "u", "name": "Unknown Spot", "grade": null, "left_right_index": 999999, "area_uuid": "flat"},
            {"uuid": "p", "name": "Pedestal Route", "grade": "5.8", "left_right_index": null, "area_uuid": "ped"}
        ],
        "areas": [
            {"uuid": "park", "name": "East Bluff", "parent_uuid": null, "lat": 43.4136, "lng": -89.7124},
            {"uuid": "flat", "name": "4. Flatiron", "parent_uuid": "park", "lat": 43.41363, "lng": -89.71238},
            {"uuid": "ped", "name": "05: Pedestal Buttress", "parent_uuid": "park", "lat": null, "lng": null}
        ]
    }"#;

    fn names(json: &str) -> Vec<String> {
        let v: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
        v.iter()
            .map(|c| c["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_catalog_answers_like_the_pack() {
        let c = Catalog::new(LISTING).unwrap();
        assert_eq!(c.climbs(), 4);
        assert_eq!(
            names(&c.search("flat", 30)),
            ["Big Flat Iron", "The Flatiron"]
        );
        assert_eq!(names(&c.search("flat", 1)), ["Big Flat Iron"]);
        assert_eq!(c.search("  ", 30), "[]");
        // Left to right, the placeholder index last.
        assert_eq!(
            names(&c.climbs_in("flat")),
            ["The Flatiron", "Big Flat Iron", "Unknown Spot"]
        );
        // Pedestal has no point of its own, so it sits at East Bluff's.
        let near: Vec<serde_json::Value> =
            serde_json::from_str(&c.walls_near(43.41363, -89.71238, 150.0, 6)).unwrap();
        assert_eq!(near[0]["uuid"], "flat");
        assert_eq!(near[1]["uuid"], "ped");
        assert!(near[0]["distance_m"].as_f64().unwrap() < 1.0);
        assert_eq!(
            names(&c.tagged_order(r#"[["local:x", "Mystery"], ["b", "Big"], ["t", "The"]]"#)),
            ["The Flatiron", "Big Flat Iron", "Mystery"]
        );
        assert_eq!(c.tagged_order("not json"), "[]");
        let n: serde_json::Value =
            serde_json::from_str(&c.near("", 43.41363, -89.71238, "p")).unwrap();
        assert_eq!(n["area_name"], "4. Flatiron");
        assert_eq!(n["tagged"][0]["uuid"], "p");
        let n: serde_json::Value =
            serde_json::from_str(&c.near("", f64::NAN, f64::NAN, "")).unwrap();
        assert_eq!(n["area_name"], serde_json::Value::Null);
        assert!((metres(43.0, -89.0, 43.0, -89.0)).abs() < 1e-9);
        assert!((metres(43.0, -89.0, 43.001, -89.0) - 111.19).abs() < 0.1);
    }

    fn issues(json: &str) -> Vec<(String, String)> {
        let v: Vec<serde_json::Value> = serde_json::from_str(json).unwrap();
        v.iter()
            .map(|i| {
                (
                    i["level"].as_str().unwrap().to_string(),
                    i["at"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn sidecar(lines: &str) -> String {
        format!(
            r#"{{"schema": "climbid-engine/topo@1", "photo": {{"id": "p1", "width": 400, "height": 300, "role": "reference", "area_uuid": "{FLAT}"}},
               "lines": {lines}}}"#
        )
    }

    const FLAT: &str = "2a82b15c-6cae-57d6-a74f-d83fd841eac0";
    const BIG: &str = "8d002171-91e2-571a-b168-d055a6ebeebc";
    const THE: &str = "d2b37cb1-3d2c-5dbd-81b6-cb950ecf1fa2";

    fn checker() -> Checker {
        Checker::new(&format!(
            r#"{{"climbs": [
                {{"uuid": "{BIG}", "name": "Big Flat Iron", "grade": "5.4", "left_right_index": 2, "area_uuid": "{FLAT}"}},
                {{"uuid": "{THE}", "name": "The Flatiron", "grade": "5.6", "left_right_index": 1, "area_uuid": "{FLAT}"}}],
              "areas": [{{"uuid": "{FLAT}", "name": "4. Flatiron", "parent_uuid": null, "lat": 43.4, "lng": -89.7}}]}}"#
        ))
    }

    #[test]
    fn the_checker_finds_what_the_server_would() {
        let c = checker();
        assert!(c.has_pack());
        let line = |uuid: &str, x: f64| {
            let name = match uuid {
                BIG => "Big Flat Iron",
                THE => "The Flatiron",
                _ => "n",
            };
            format!(
                r#"{{"climb_uuid": "{uuid}", "climb_name": "{name}", "points": [[{x}, 0.9], [{x}, 0.1]], "start": "ground", "end": "top"}}"#
            )
        };
        // Two good lines in OpenBeta's order: nothing to say.
        let ok = sidecar(&format!("[{}, {}]", line(THE, 0.2), line(BIG, 0.6)));
        assert_eq!(issues(&c.check(&ok, "p1")), vec![]);
        // Swapped starts: a warning, as after a save.
        let swapped = sidecar(&format!("[{}, {}]", line(THE, 0.6), line(BIG, 0.2)));
        let got = issues(&c.check(&swapped, "p1"));
        assert!(got.iter().any(|(l, _)| l == "warning"), "{got:?}");
        // One line per climb, an unknown climb, and the wrong photo id: errors.
        let twice = sidecar(&format!("[{}, {}]", line(THE, 0.2), line(THE, 0.6)));
        assert!(
            issues(&c.check(&twice, "p1"))
                .iter()
                .any(|(l, at)| l == "error" && at.starts_with("lines[1]"))
        );
        let unknown = sidecar(&format!(
            "[{}]",
            line("00000000-0000-4000-8000-0000000000ff", 0.2)
        ));
        assert!(
            issues(&c.check(&unknown, "p1"))
                .iter()
                .any(|(l, at)| l == "error" && at.starts_with("lines[0]"))
        );
        assert!(
            issues(&c.check(&ok, "other"))
                .iter()
                .any(|(l, at)| l == "error" && at == "photo.id")
        );
        // Not a sidecar at all.
        assert_eq!(
            issues(&c.check("{", "p1")),
            vec![("error".to_string(), "(sidecar)".to_string())]
        );
    }

    #[test]
    fn without_a_pack_climbs_are_not_checked() {
        for listing in ["", r#"{"climbs": [], "areas": []}"#, "nonsense"] {
            let c = Checker::new(listing);
            assert!(!c.has_pack(), "{listing}");
            let s = sidecar(
                r#"[{"climb_uuid": "00000000-0000-4000-8000-0000000000ff", "climb_name": "n", "points": [[0.2, 0.9], [0.2, 0.1]], "start": "ground", "end": "top"}]"#,
            );
            assert_eq!(issues(&c.check(&s, "p1")), vec![], "{listing}");
        }
    }

    #[test]
    fn carry_picks_answers_like_the_crate() {
        let mut c = CarryPicks::new(1000.0, 800.0, 1000.0, 800.0);
        c.line(&[0.5, 0.9, 0.5, 0.6, 0.5, 0.3], &[1, 2]);
        c.line(&[0.05, 0.9, 0.05, 0.1], &[]);
        let picks = [
            0.2, 0.2, 0.1, 0.1, 0.8, 0.2, 0.7, 0.1, 0.8, 0.8, 0.7, 0.7, 0.2, 0.8, 0.1, 0.7,
        ];
        let v: serde_json::Value = serde_json::from_str(&c.run(&picks)).unwrap();
        let src = [[0.5, 0.9], [0.5, 0.6], [0.5, 0.3]];
        let want = carry::by_picks(
            &[carry::Source {
                points: &src,
                hidden: &[[1, 2]],
            }],
            (1000.0, 800.0),
            (1000.0, 800.0),
            &[
                ([0.2, 0.2], [0.1, 0.1]),
                ([0.8, 0.2], [0.7, 0.1]),
                ([0.8, 0.8], [0.7, 0.7]),
                ([0.2, 0.8], [0.1, 0.7]),
            ],
            carry::STEP,
        )
        .unwrap();
        let w = want[0].as_ref().unwrap();
        assert_eq!(v["lines"][0]["points"], serde_json::json!(w.points));
        assert_eq!(v["lines"][0]["hidden"], serde_json::json!(w.hidden));
        assert_eq!(
            v["lines"][1],
            serde_json::Value::Null,
            "lands off the photo"
        );
        let v: serde_json::Value = serde_json::from_str(&c.run(&picks[..12])).unwrap();
        assert!(v["refused"].as_str().unwrap().contains("at least 4"));
        assert_eq!((carry_min_picks(), carry_max_picks()), (4, 12));
    }

    #[test]
    fn an_odd_trailing_number_is_ignored() {
        assert_eq!(
            editable(&[0.5, 0.9, 0.5, 0.1, 0.7], &[]),
            vec![2.0, 0.5, 0.9, 0.5, 0.1]
        );
    }
}
