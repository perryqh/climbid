//! Shaping an identification into the answer the identify contract describes:
//! the status, the climbs with their lines, "not sure" walls and the retake hint.
//!
//! The server and the phone (offline identify, issue 167) both answer with this,
//! so an answer made on the phone reads exactly like the server's.

use crate::identify::{Candidate, Identification};
use crate::transfer::{Params, Tier};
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
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LineOut {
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
                    Some(LineOut {
                        points: p
                            .points
                            .iter()
                            .map(|q| [round(q[0]), round(q[1])])
                            .collect(),
                        dashed: p.dashed.clone(),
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
