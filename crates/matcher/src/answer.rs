//! Shaping an identification into the answer the identify contract describes:
//! the status, the climbs with their lines, "not sure" walls and the retake hint.
//!
//! The server and the phone (offline identify, issue 167) both answer with this,
//! so an answer made on the phone reads exactly like the server's.

use crate::identify::{Candidate, Identification};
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
/// A fix worse than this may put the phone at the wrong wall.
const POOR_ACCURACY_M: f64 = 75.0;

/// What to change in the next photo when nothing matched, as a code the page
/// turns into words. None for a match, and for `no_coverage` with a good fix
/// (a retake won't help: there's nothing to match yet).
pub fn retake_hint(
    status: &str,
    unsure: bool,
    features: usize,
    gps: Option<[f64; 2]>,
    accuracy_m: Option<f64>,
) -> Option<&'static str> {
    if status == "match" {
        return None;
    }
    if features < FEW_FEATURES {
        return Some("more_rock");
    }
    if unsure {
        return Some("step_back");
    }
    if gps.is_none() {
        return Some("no_location");
    }
    if status == "no_coverage" {
        return accuracy_m
            .is_some_and(|a| a > POOR_ACCURACY_M)
            .then_some("poor_location");
    }
    Some("different_angle")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identify::{IdentifiedLine, Verdict};
    use crate::transfer::{Method, Projected};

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
}
