//! Shaping an identification into the answer the identify contract describes:
//! the status, the climbs with their lines, "not sure" walls and the retake hint.
//!
//! The server and the phone (offline identify, issue 167) both answer with this,
//! so an answer made on the phone reads exactly like the server's.

use crate::identify::{Candidate, Identification};
use crate::matcher::Extracted;
use crate::transfer::{Params, Tier};
use climbid_engine_topo::format::{Shape, StartKind};
use serde::Serialize;

/// A wall the photo might show, when identify isn't sure (contract 1.1).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SuggestionOut {
    pub area_uuid: String,
    /// The wall's name, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClimbOut {
    pub climb_uuid: String,
    pub name: String,
    pub tier: &'static str,
    pub line: Option<LineOut>,
    /// YDS grade, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    /// The climb's Mountain Project page, when the pack has its id (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mountain_project_url: Option<String>,
    /// A boulder problem that starts sitting (contract 2.5). Left out when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sit_start: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LineOut {
    /// `pin` for a boulder problem: `points` is its start, then its top-out when
    /// marked, and `dashed` is empty (contract 2.5). Left out for a route line.
    #[serde(skip_serializing_if = "Shape::is_line")]
    pub shape: Shape,
    /// A pin placed roughly: the problem goes about here, its start not yet
    /// confirmed (contract 2.5). Left out when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
    pub points: Vec<[f64; 2]>,
    pub dashed: Vec<bool>,
}

/// The parts of a response that come from the identification.
pub struct Shaped {
    pub status: &'static str,
    /// A match that only just verified ([`Identification::new_view`]): the photo
    /// would make a useful new reference photo.
    pub new_view: bool,
    pub area_uuid: Option<String>,
    pub climbs: Vec<ClimbOut>,
    pub suggestions: Vec<SuggestionOut>,
}

/// `match`, `no_match` or `no_coverage`, the best match's area, the climbs, and for a
/// "not sure" verdict up to three walls it might be, as the contract shapes them.
///
/// `no_coverage` means no reference photo lies within `radius_m` of the fix. The
/// matcher still tries far references when nothing near matches (phone fixes under a
/// cliff can be kilometres off), so a bad fix can still come back as `match`.
pub fn shape(id: &Identification, radius_m: f64, p: &Params) -> Shaped {
    let near = |c: &&Candidate| c.distance_m.is_none_or(|d| d <= radius_m);
    let status = if id.matched() {
        "match"
    } else if !id.candidates.iter().any(|c| near(&c)) {
        "no_coverage"
    } else {
        "no_match"
    };
    let area = id.best().and_then(|c| c.area_uuid.clone());
    let round = |v: f64| (v * 10_000.0).round() / 10_000.0;
    let climbs = id
        .lines
        .iter()
        .map(|l| {
            let p = &l.line;
            let (tier, line) = match p.tier {
                Tier::Low => ("legend_only", None),
                t => (
                    if t == Tier::High { "solid" } else { "dashed" },
                    Some(match p.shape {
                        Shape::Line => LineOut {
                            shape: Shape::Line,
                            approximate: false,
                            points: p.points.iter().map(|q| q.map(round)).collect(),
                            dashed: p.dashed.clone(),
                        },
                        // Its start and top-out, not the samples between them.
                        Shape::Pin => LineOut {
                            shape: Shape::Pin,
                            approximate: p.approximate,
                            points: pin_ends(&p.points).map(|q| q.map(round)).collect(),
                            dashed: vec![],
                        },
                    }),
                ),
            };
            ClimbOut {
                climb_uuid: p.climb_uuid.clone(),
                name: p.climb_name.clone(),
                tier,
                line,
                grade: None,
                mountain_project_url: None,
                sit_start: p.start == StartKind::Sit,
            }
        })
        .collect();
    // Untagged references name no wall the app could show, so they're left out.
    let mut suggestions: Vec<SuggestionOut> = Vec::new();
    for c in id.unsure_top() {
        if let Some(a) = &c.area_uuid
            && !suggestions.iter().any(|s| &s.area_uuid == a)
        {
            suggestions.push(SuggestionOut {
                area_uuid: a.clone(),
                name: None,
            });
        }
    }
    Shaped {
        status,
        new_view: id.new_view(p),
        area_uuid: area,
        climbs,
        suggestions,
    }
}

/// A projected pin's start and, when it has one, its top-out: the first and
/// last of its samples.
fn pin_ends(points: &[[f64; 2]]) -> impl Iterator<Item = &[f64; 2]> {
    let last = (points.len() > 1).then(|| points.last()).flatten();
    points.first().into_iter().chain(last)
}

/// Below this many keypoints the photo holds little rock texture: mostly sky,
/// trees or blur.
const FEW_FEATURES: usize = 400;
/// Side of the grid [`PhotoStats`] counts features in (8 x 8, as the phone's
/// photo check and the matcher's spread use).
const GRID: usize = crate::transfer::SPREAD_GRID;
/// Features in fewer of the grid's cells than this: little rock in the frame.
/// From the phone's photo check (photo-check.js, issue 164): a photo two thirds
/// sky still had features in 24 cells, a thin strip of rock at the bottom 16.
const FEW_CELLS: usize = 20;
/// Median feature score under this: the rock's detail is faint (blur, focus).
/// Also from photo-check.js: sharp field photos had medians of 0.14 to 0.19,
/// 3 px of blur put them under 0.10.
const WEAK_SCORE: f32 = 0.1;
/// The top of the photo is empty (sky) when its top two grid rows have
/// features in at most this many of their 16 cells...
const EMPTY_TOP_CELLS: usize = 2;
/// ...and the whole photo in fewer than this many cells (a quarter sky leaves
/// 48): a photo that's rock nearly everywhere else gains little from aiming lower.
const EMPTY_TOP_MAX_CELLS: usize = 44;
/// A fix worse than this may put the phone at the wrong wall.
const POOR_ACCURACY_M: f64 = 75.0;
/// A "not sure" wall looking smaller than this, against its reference photo:
/// walk closer.
const SMALL_WALL: f64 = 0.6;
/// A "not sure" wall looking bigger than this: only part of it is in frame, so
/// step back.
const BIG_WALL: f64 = 1.8;
/// A "not sure" wall whose reference centre lands this far from the photo's
/// centre (as a fraction of the photo) lies off to that side: turn towards it.
const OFF_CENTRE: f64 = 0.25;
/// Past this far off the photo the fit is too loose to say which way to turn.
const WILD_CENTRE: f64 = 1.5;

/// What a photo's own features say about it: how many, how strong and where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoStats {
    pub features: usize,
    /// Median detection score; faint detail (blur, focus) scores low.
    pub median_score: f32,
    /// Where the features lie, when the photo was sent whole. A closer look
    /// (crops) has none: a crop's empty corner says nothing about the photo.
    pub layout: Option<Layout>,
}

/// How a photo's features spread over an 8 x 8 grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Cells holding at least one feature.
    pub cells: usize,
    /// Of those, cells in the top two rows.
    pub top_cells: usize,
}

impl PhotoStats {
    /// Stats of a photo sent whole.
    pub fn of(photo: &Extracted) -> Self {
        let mut cells = [false; GRID * GRID];
        for i in 0..photo.len() {
            let cell = |v: f64| ((v * GRID as f64) as usize).min(GRID - 1);
            let [x, y] = photo.point(i);
            cells[cell(y) * GRID + cell(x)] = true;
        }
        Self {
            layout: Some(Layout {
                cells: cells.iter().filter(|c| **c).count(),
                top_cells: cells[..2 * GRID].iter().filter(|c| **c).count(),
            }),
            ..Self::without_layout(photo)
        }
    }

    /// Stats of a closer look: the crop with the most features, no layout.
    pub fn of_crops<'a>(crops: impl IntoIterator<Item = &'a Extracted>) -> Self {
        crops
            .into_iter()
            .max_by_key(|c| c.len())
            .map_or(Self::NONE, Self::without_layout)
    }

    const NONE: Self = Self {
        features: 0,
        median_score: 0.0,
        layout: None,
    };

    fn without_layout(photo: &Extracted) -> Self {
        let mut scores: Vec<f32> = (0..photo.len()).map(|i| photo.score(i)).collect();
        scores.sort_by(f32::total_cmp);
        Self {
            features: scores.len(),
            median_score: scores
                .get(scores.len().saturating_sub(1) / 2)
                .copied()
                .unwrap_or(0.0),
            layout: None,
        }
    }
}

/// Everything the retake hint is chosen from.
pub struct Miss<'a> {
    pub status: &'a str,
    /// The wall most likely in a "not sure" answer that names one (the first of
    /// [`Identification::unsure_top`] when there are suggestions).
    pub unsure: Option<&'a Candidate>,
    pub photo: PhotoStats,
    pub gps: Option<[f64; 2]>,
    pub accuracy_m: Option<f64>,
}

impl<'a> Miss<'a> {
    /// The miss an answer describes: `shaped` is what [`shape`] made of `id`.
    pub fn of(
        id: &'a Identification,
        shaped: &'a Shaped,
        photo: PhotoStats,
        gps: Option<[f64; 2]>,
        accuracy_m: Option<f64>,
    ) -> Self {
        let unsure = if shaped.suggestions.is_empty() {
            None
        } else {
            id.unsure_top().into_iter().next()
        };
        Self {
            status: shaped.status,
            unsure,
            photo,
            gps,
            accuracy_m,
        }
    }
}

/// Every code [`retake_hint`] can give, as the identify contract lists them.
pub const RETAKE_CODES: [&str; 11] = [
    "more_rock",
    "blurry",
    "step_back",
    "step_closer",
    "turn_left",
    "turn_right",
    "aim_higher",
    "aim_lower",
    "no_location",
    "poor_location",
    "different_angle",
];

/// What to change in the next photo when nothing matched, as a code the page
/// turns into words (contract `retake`). None for a match, and for
/// `no_coverage` with a good fix (a retake won't help: there's nothing to
/// match yet). The photo's own problems come first, then how a nearly-matched
/// wall sits in it, then location.
pub fn retake_hint(m: &Miss) -> Option<&'static str> {
    if m.status == "match" {
        return None;
    }
    let photo = &m.photo;
    if photo.features < FEW_FEATURES || photo.layout.is_some_and(|l| l.cells < FEW_CELLS) {
        return Some("more_rock");
    }
    // Without coverage nothing is near to match, however sharp the photo.
    if m.status == "no_match" && photo.median_score < WEAK_SCORE {
        return Some("blurry");
    }
    if let Some(c) = m.unsure {
        return Some(framing(c));
    }
    if m.status == "no_match"
        && photo
            .layout
            .is_some_and(|l| l.top_cells <= EMPTY_TOP_CELLS && l.cells < EMPTY_TOP_MAX_CELLS)
    {
        return Some("aim_lower");
    }
    if m.gps.is_none() {
        return Some("no_location");
    }
    if m.status == "no_coverage" {
        return m
            .accuracy_m
            .is_some_and(|a| a > POOR_ACCURACY_M)
            .then_some("poor_location");
    }
    Some("different_angle")
}

/// How to reframe a nearly-matched wall: by its size against its reference
/// photo, then by which side of the photo it lies. `step_back` when neither
/// says anything (the hint "not sure" answers always had).
fn framing(c: &Candidate) -> &'static str {
    if let Some(w) = c.warp.filter(|w| !w.folds) {
        if w.scale < SMALL_WALL {
            return "step_closer";
        }
        if w.scale > BIG_WALL {
            return "step_back";
        }
    }
    let Some([x, y]) = c.centre else {
        return "step_back";
    };
    let (dx, dy) = (x - 0.5, y - 0.5);
    if dx.abs().max(dy.abs()) > WILD_CENTRE {
        return "step_back";
    }
    if dx.abs() >= dy.abs() && dx.abs() > OFF_CENTRE {
        if dx < 0.0 { "turn_left" } else { "turn_right" }
    } else if dy.abs() > OFF_CENTRE {
        if dy < 0.0 { "aim_higher" } else { "aim_lower" }
    } else {
        "step_back"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::homography::Warp;
    use crate::identify::{IdentifiedLine, Verdict};
    use crate::transfer::{Method, Projected};
    use crate::xfeat::XFeature;

    fn projected(shape: Shape, points: Vec<[f64; 2]>) -> Projected {
        let segments = points.len().saturating_sub(1);
        Projected {
            climb_uuid: "local:the-egg".into(),
            climb_name: "The Egg".into(),
            shape,
            approximate: true,
            start: StartKind::Sit,
            points,
            dashed: vec![false; segments],
            hidden: vec![false; segments],
            tier: Tier::High,
            method: Method::Global,
            corridor_matches: 50,
            inliers: 50,
            in_frame: 1.0,
            supported: 1.0,
        }
    }

    fn matched(lines: Vec<Projected>) -> Identification {
        Identification {
            gps: None,
            candidates: vec![Candidate {
                reference: "r".into(),
                distance_m: None,
                matches: 300,
                inliers: 100,
                inlier_ratio: 0.3,
                spread: 0.5,
                warp: None,
                same_rock: true,
                area_uuid: Some("a".into()),
                centre: None,
                scale: 1.0,
            }],
            out_of_range: 0,
            fell_back: false,
            verdict: Verdict::Match {
                reference: "r".into(),
            },
            lines: lines
                .into_iter()
                .map(|line| IdentifiedLine {
                    reference: "r".into(),
                    line,
                })
                .collect(),
            crop: None,
        }
    }

    #[test]
    fn a_pin_answers_with_its_start_and_top_out_only() {
        let samples: Vec<[f64; 2]> = (0..=10).map(|i| [0.4, 0.9 - 0.03 * f64::from(i)]).collect();
        let s = shape(
            &matched(vec![projected(Shape::Pin, samples)]),
            150.0,
            &Params::default(),
        );
        let c = &s.climbs[0];
        assert!(c.sit_start);
        let line = c.line.as_ref().unwrap();
        assert_eq!(line.shape, Shape::Pin);
        assert!(line.approximate);
        assert_eq!(line.points, vec![[0.4, 0.9], [0.4, 0.6]]);
        assert_eq!(line.dashed, [] as [bool; 0]);
        let v = serde_json::to_value(c).unwrap();
        assert_eq!(v["line"]["shape"], "pin");
        assert_eq!(v["line"]["approximate"], true);
        assert_eq!(v["sit_start"], true);

        let s = shape(
            &matched(vec![projected(Shape::Pin, vec![[0.4, 0.9]])]),
            150.0,
            &Params::default(),
        );
        assert_eq!(s.climbs[0].line.as_ref().unwrap().points, vec![[0.4, 0.9]]);
    }

    #[test]
    fn a_route_line_answers_as_before() {
        let mut p = projected(Shape::Line, vec![[0.4, 0.9], [0.42, 0.5], [0.45, 0.1]]);
        p.approximate = false;
        p.start = StartKind::Ground;
        let s = shape(&matched(vec![p]), 150.0, &Params::default());
        let v = serde_json::to_value(&s.climbs[0]).unwrap();
        assert_eq!(v["line"]["points"].as_array().unwrap().len(), 3);
        for gone in ["shape", "approximate"] {
            assert!(v["line"].get(gone).is_none(), "{v}");
        }
        assert!(v.get("sit_start").is_none(), "{v}");
    }

    const FIX: Option<[f64; 2]> = Some([43.41, -89.73]);
    const WALL: Warp = Warp {
        folds: false,
        scale: 1.0,
        scale_range: 1.5,
        anisotropy: 1.2,
    };

    /// A photo with `n` features of score `score`, laid out row by row over
    /// the rows of the 8 x 8 grid from `first_row` down.
    fn photo(n: usize, score: f32, first_row: usize) -> Extracted {
        let rows = GRID - first_row;
        let features: Vec<XFeature> = (0..n)
            .map(|i| {
                let (cell, row) = (i % GRID, first_row + (i / GRID) % rows);
                XFeature {
                    pt: [
                        (cell as f64 + 0.5) / GRID as f64,
                        (row as f64 + 0.5) / GRID as f64,
                    ],
                    score,
                    desc: vec![0.125; 64],
                }
            })
            .collect();
        Extracted::from_features(1600, 1200, &features)
    }

    /// Rock everywhere, sharp.
    fn good() -> PhotoStats {
        PhotoStats::of(&photo(2000, 0.16, 0))
    }

    fn unsure(scale: f64, centre: Option<[f64; 2]>) -> Candidate {
        Candidate {
            reference: "r".into(),
            distance_m: Some(20.0),
            matches: 300,
            inliers: 25,
            inlier_ratio: 0.08,
            spread: 0.1,
            warp: Some(Warp { scale, ..WALL }),
            same_rock: false,
            area_uuid: Some("a".into()),
            centre,
            scale: 1.0,
        }
    }

    fn miss<'a>(status: &'a str, unsure: Option<&'a Candidate>, photo: PhotoStats) -> Miss<'a> {
        Miss {
            status,
            unsure,
            photo,
            gps: FIX,
            accuracy_m: Some(8.0),
        }
    }

    fn hint(m: &Miss) -> Option<&'static str> {
        let code = retake_hint(m);
        if let Some(c) = code {
            assert!(RETAKE_CODES.contains(&c), "{c} isn't in RETAKE_CODES");
        }
        code
    }

    #[test]
    fn photo_stats_count_cells_and_read_the_median_score() {
        let full = good();
        assert_eq!(full.features, 2000);
        assert!((full.median_score - 0.16).abs() < 1e-6);
        assert_eq!(
            full.layout,
            Some(Layout {
                cells: 64,
                top_cells: 16
            })
        );
        // Rock in the bottom two thirds only: nothing in the top two rows.
        let low = PhotoStats::of(&photo(2000, 0.16, 3)).layout.unwrap();
        assert_eq!((low.cells, low.top_cells), (40, 0));
        // A closer look keeps the busiest crop's numbers, without a layout.
        let (a, b) = (photo(500, 0.05, 0), photo(900, 0.2, 4));
        let crops = PhotoStats::of_crops([&a, &b]);
        assert_eq!((crops.features, crops.layout), (900, None));
        assert!((crops.median_score - 0.2).abs() < 1e-6);
        assert_eq!(PhotoStats::of_crops([]).features, 0);
    }

    #[test]
    fn a_match_needs_no_retake() {
        let thin = PhotoStats::of(&photo(10, 0.01, 7));
        assert_eq!(hint(&miss("match", None, thin)), None);
    }

    #[test]
    fn the_photos_own_problems_come_first() {
        // Few features, or features in few cells: fill the frame with rock.
        let few = PhotoStats::of(&photo(120, 0.16, 0));
        assert_eq!(hint(&miss("no_match", None, few)), Some("more_rock"));
        // 2000 features, but all in the bottom two rows (16 cells).
        let strip = PhotoStats::of(&photo(2000, 0.16, 6));
        assert_eq!(hint(&miss("no_match", None, strip)), Some("more_rock"));
        // Faint detail everywhere: blur, even when a wall nearly matched.
        let soft = PhotoStats::of(&photo(2000, 0.07, 0));
        let c = unsure(1.0, Some([0.1, 0.5]));
        assert_eq!(hint(&miss("no_match", Some(&c), soft)), Some("blurry"));
        // Not without coverage: location is the problem there.
        assert_eq!(hint(&miss("no_coverage", None, soft)), None);
        // A closer look has no layout, so only the count and blur can speak.
        let crop = PhotoStats::of_crops([&photo(2000, 0.16, 6)]);
        assert_eq!(hint(&miss("no_match", None, crop)), Some("different_angle"));
    }

    #[test]
    fn sky_at_the_top_says_aim_lower() {
        // Top three rows empty: 40 cells of rock, none in the top two rows.
        let sky = PhotoStats::of(&photo(2000, 0.16, 3));
        assert_eq!(hint(&miss("no_match", None, sky)), Some("aim_lower"));
        // Not without coverage: there's nothing to match wherever it aims.
        assert_eq!(hint(&miss("no_coverage", None, sky)), None);
        // A quarter sky, rock in the other 48 cells: sky isn't the problem.
        let mostly = PhotoStats::of(&photo(2000, 0.16, 2));
        assert_eq!(
            hint(&miss("no_match", None, mostly)),
            Some("different_angle")
        );
    }

    #[test]
    fn a_nearly_matched_wall_says_how_to_reframe_it() {
        let say = |scale: f64, centre: Option<[f64; 2]>| {
            let c = unsure(scale, centre);
            hint(&miss("no_match", Some(&c), good()))
        };
        // By size first: half the size of its reference, or twice it.
        assert_eq!(say(0.4, Some([0.1, 0.5])), Some("step_closer"));
        assert_eq!(say(2.5, Some([0.1, 0.5])), Some("step_back"));
        // Then which side of the photo the wall's centre is on.
        assert_eq!(say(1.0, Some([0.1, 0.55])), Some("turn_left"));
        assert_eq!(say(1.0, Some([0.95, 0.4])), Some("turn_right"));
        assert_eq!(say(1.0, Some([0.6, -0.2])), Some("aim_higher"));
        assert_eq!(say(1.0, Some([0.45, 0.9])), Some("aim_lower"));
        // The bigger offset wins.
        assert_eq!(say(1.0, Some([0.2, 1.1])), Some("aim_lower"));
        // Centred, no fit, or a fit throwing the centre far off: step back.
        assert_eq!(say(1.0, Some([0.55, 0.45])), Some("step_back"));
        assert_eq!(say(1.0, None), Some("step_back"));
        assert_eq!(say(1.0, Some([-3.0, 0.5])), Some("step_back"));
        // A folded warp's scale means nothing: go by the centre.
        let mut c = unsure(0.0, Some([0.1, 0.5]));
        c.warp = Some(Warp {
            folds: true,
            ..WALL
        });
        assert_eq!(hint(&miss("no_match", Some(&c), good())), Some("turn_left"));
    }

    #[test]
    fn location_comes_last() {
        let no_fix = Miss {
            gps: None,
            ..miss("no_match", None, good())
        };
        assert_eq!(hint(&no_fix), Some("no_location"));
        let rough = Miss {
            accuracy_m: Some(300.0),
            ..miss("no_coverage", None, good())
        };
        assert_eq!(hint(&rough), Some("poor_location"));
        // Nothing near a good fix: a retake won't help.
        assert_eq!(hint(&miss("no_coverage", None, good())), None);
        assert_eq!(
            hint(&miss("no_match", None, good())),
            Some("different_angle")
        );
    }

    #[test]
    fn a_miss_takes_its_wall_from_a_not_sure_answer_with_suggestions() {
        let id = Identification {
            gps: FIX,
            candidates: vec![unsure(1.0, Some([0.1, 0.5]))],
            out_of_range: 0,
            fell_back: false,
            verdict: Verdict::Unsure {
                top: vec!["r".into()],
            },
            lines: vec![],
            crop: None,
        };
        let p = Params::default();
        let shaped = shape(&id, 150.0, &p);
        let m = Miss::of(&id, &shaped, good(), FIX, None);
        assert_eq!(m.unsure.map(|c| c.reference.as_str()), Some("r"));
        assert_eq!(hint(&m), Some("turn_left"));
        // An untagged reference makes no suggestion, so no wall to frame.
        let mut untagged = id.clone();
        untagged.candidates[0].area_uuid = None;
        let shaped = shape(&untagged, 150.0, &p);
        assert!(
            Miss::of(&untagged, &shaped, good(), FIX, None)
                .unsure
                .is_none()
        );
    }
}
