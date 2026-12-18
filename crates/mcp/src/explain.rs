//! Why identify answered as it did, in plain words: for each close reference,
//! every check a match (or a "not sure") needs, whether it passed, and by how
//! much it missed. The checks and thresholds are the matcher's own
//! (`Candidate::verified`, `Candidate::plausible`, `Warp::plausible`), so this
//! can't drift from what identify decides.

use climbid_engine_matcher::homography::{MAX_ANISOTROPY, MAX_SCALE, MIN_SCALE};
use climbid_engine_matcher::identify::{Candidate, Identification, UNSURE_TOP, Verdict};
use climbid_engine_matcher::transfer::Params;
use schemars::JsonSchema;
use serde::Serialize;

/// One test a reference must pass.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Check {
    /// `inliers`, `inlier_ratio`, `spread`, `warp_fit`, `warp_folds`,
    /// `warp_scale` or `warp_anisotropy`.
    pub name: &'static str,
    pub passed: bool,
    /// What the reference has. None where there is no number (no fit, a fold).
    pub value: Option<f64>,
    /// What it needs, like ">= 40" or "1/6 to 6".
    pub needs: String,
    /// How far from passing, in the check's own unit; None when it passed.
    pub short_by: Option<f64>,
}

/// How one close reference fared.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Reference {
    pub reference: String,
    /// Its `OpenBeta` area, or the photo id when it has none.
    pub wall: String,
    pub inliers: usize,
    /// Every check a match needs.
    pub match_checks: Vec<Check>,
    /// Passed them all: identify matched it (or would have, ranked first).
    pub verified: bool,
    /// Good enough to name in a "not sure" answer.
    pub plausible: bool,
    /// The failed match checks, in words.
    pub missed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Explanation {
    /// match, `not_sure` or `no_match`.
    pub verdict: &'static str,
    /// One or two sentences.
    pub summary: String,
    /// The closest references, best first, one per wall, at most [`UNSURE_TOP`].
    pub closest: Vec<Reference>,
    pub references_compared: usize,
    /// References farther than the radius that were never compared.
    pub out_of_range: usize,
    /// Nothing near the location matched, so far references were tried too.
    pub fell_back: bool,
}

fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn at_least(name: &'static str, value: f64, min: f64) -> Check {
    let passed = value >= min;
    Check {
        name,
        passed,
        value: Some(round(value)),
        needs: format!(">= {}", round(min)),
        short_by: (!passed).then(|| round(min - value)),
    }
}

/// Every check [`Candidate::verified`] makes, one by one.
pub fn match_checks(c: &Candidate, p: &Params) -> Vec<Check> {
    let mut out = vec![
        at_least("inliers", c.inliers as f64, p.min_global as f64),
        at_least("inlier_ratio", c.inlier_ratio, p.min_ratio),
        at_least("spread", c.spread, p.min_spread),
    ];
    let Some(w) = c.warp else {
        out.push(Check {
            name: "warp_fit",
            passed: false,
            value: None,
            needs: "a photo-wide homography".into(),
            short_by: None,
        });
        return out;
    };
    out.push(Check {
        name: "warp_folds",
        passed: !w.folds,
        value: None,
        needs: "no fold".into(),
        short_by: None,
    });
    // A folded fit has no meaningful scale or stretch: say only that it folds.
    if w.folds {
        return out;
    }
    let scale_ok = (MIN_SCALE..=MAX_SCALE).contains(&w.scale);
    out.push(Check {
        name: "warp_scale",
        passed: scale_ok,
        value: Some(round(w.scale)),
        needs: "1/6 to 6".into(),
        short_by: (!scale_ok).then(|| {
            round(if w.scale < MIN_SCALE {
                MIN_SCALE - w.scale
            } else {
                w.scale - MAX_SCALE
            })
        }),
    });
    let stretch_ok = w.anisotropy <= MAX_ANISOTROPY;
    out.push(Check {
        name: "warp_anisotropy",
        passed: stretch_ok,
        value: Some(round(w.anisotropy)),
        needs: format!("<= {MAX_ANISOTROPY}"),
        short_by: (!stretch_ok).then(|| round(w.anisotropy - MAX_ANISOTROPY)),
    });
    out
}

/// A failed check in words.
fn words(c: &Check) -> String {
    match (c.name, c.value, c.short_by) {
        ("warp_fit", ..) => "no photo-wide fit between the two photos".into(),
        ("warp_folds", ..) => "the photo-wide fit folds the photo over".into(),
        ("inliers", Some(v), Some(s)) => {
            format!("{v} inliers, {s} short of the {} a match needs", v + s)
        }
        (name, Some(v), Some(s)) => {
            let what = match name {
                "inlier_ratio" => "inlier ratio",
                "spread" => "spread",
                "warp_scale" => "scale",
                _ => "stretch",
            };
            format!("{what} {v} (needs {}, off by {s})", c.needs)
        }
        (name, ..) => format!("{name} failed"),
    }
}

fn reference(c: &Candidate, p: &Params) -> Reference {
    let checks = match_checks(c, p);
    Reference {
        reference: c.reference.clone(),
        wall: c.wall().to_string(),
        inliers: c.inliers,
        missed: checks.iter().filter(|k| !k.passed).map(words).collect(),
        verified: c.verified(p),
        plausible: c.plausible(p),
        match_checks: checks,
    }
}

/// Explains `id`, which identify decided with `p`.
pub fn explain(id: &Identification, p: &Params) -> Explanation {
    // Best first, one per wall, as a "not sure" answer names them.
    let mut walls: Vec<&str> = Vec::new();
    let mut closest = Vec::new();
    for c in &id.candidates {
        if walls.contains(&c.wall()) {
            continue;
        }
        walls.push(c.wall());
        closest.push(reference(c, p));
        if closest.len() == UNSURE_TOP {
            break;
        }
    }
    let (verdict, summary) = match (&id.verdict, closest.first()) {
        (Verdict::Match { reference }, _) => (
            "match",
            format!(
                "Matched {reference}: it passed every check. Nothing to explain about an abstain."
            ),
        ),
        (_, None) => (
            "no_match",
            if id.out_of_range > 0 {
                format!(
                    "No match: no reference photo was compared ({} were out of range).",
                    id.out_of_range
                )
            } else {
                "No match: there are no reference photos with lines to compare.".into()
            },
        ),
        (Verdict::Unsure { top }, Some(best)) => (
            "not_sure",
            format!(
                "Not sure: {} reference(s) looked plausible, but none passed every check for a match. \
                 The closest, {}, missed: {}.",
                top.len(),
                best.reference,
                best.missed.join("; ")
            ),
        ),
        (Verdict::NoMatch, Some(best)) => (
            "no_match",
            format!(
                "No match: no reference was even plausible (a \"not sure\" needs {} inliers, \
                 an inlier ratio of {} and a fit that doesn't fold). The closest, {}, missed: {}.",
                p.min_unsure,
                p.min_ratio,
                best.reference,
                best.missed.join("; ")
            ),
        ),
    };
    let summary = if id.fell_back {
        format!("{summary} Nothing near the location matched, so far references were tried too.")
    } else {
        summary
    };
    Explanation {
        verdict,
        summary,
        closest,
        references_compared: id.candidates.len(),
        out_of_range: id.out_of_range,
        fell_back: id.fell_back,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_matcher::Warp;
    use climbid_engine_matcher::identify::decide;

    const FLAT: Warp = Warp {
        folds: false,
        scale: 1.0,
        scale_range: 1.5,
        anisotropy: 1.2,
    };

    fn cand(
        reference: &str,
        area: &str,
        inliers: usize,
        spread: f64,
        warp: Option<Warp>,
    ) -> Candidate {
        Candidate {
            reference: reference.into(),
            distance_m: None,
            matches: inliers * 3,
            inliers,
            inlier_ratio: 0.33,
            spread,
            warp,
            same_rock: inliers >= Params::default().min_global,
            area_uuid: Some(area.into()),
            centre: None,
            scale: 1.0,
        }
    }

    fn id(candidates: Vec<Candidate>) -> Identification {
        Identification {
            gps: None,
            verdict: decide(&candidates, &Params::default()),
            candidates,
            out_of_range: 0,
            fell_back: false,
            lines: vec![],
            crop: None,
        }
    }

    fn check<'a>(r: &'a Reference, name: &str) -> &'a Check {
        r.match_checks.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn a_match_passes_every_check() {
        let p = Params::default();
        let e = explain(&id(vec![cand("a", "A", 300, 0.4, Some(FLAT))]), &p);
        assert_eq!(e.verdict, "match");
        assert!(e.summary.starts_with("Matched a"), "{}", e.summary);
        let r = &e.closest[0];
        assert!(r.verified && r.plausible);
        assert_eq!(r.missed, Vec::<String>::new());
        assert!(
            r.match_checks
                .iter()
                .all(|c| c.passed && c.short_by.is_none())
        );
        // The same checks identify makes, no more and no fewer.
        let names: Vec<_> = r.match_checks.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            [
                "inliers",
                "inlier_ratio",
                "spread",
                "warp_folds",
                "warp_scale",
                "warp_anisotropy"
            ]
        );
    }

    #[test]
    fn not_sure_says_which_check_missed_and_by_how_much() {
        let p = Params::default();
        // Enough inliers, but bunched on one patch.
        let e = explain(&id(vec![cand("a", "A", 300, 0.09, Some(FLAT))]), &p);
        assert_eq!(e.verdict, "not_sure");
        let r = &e.closest[0];
        assert!(!r.verified && r.plausible);
        let spread = check(r, "spread");
        assert!(!spread.passed);
        assert_eq!(spread.value, Some(0.09));
        assert_eq!(spread.needs, ">= 0.15");
        assert_eq!(spread.short_by, Some(0.06));
        assert_eq!(r.missed, ["spread 0.09 (needs >= 0.15, off by 0.06)"]);
        assert!(
            e.summary.contains("The closest, a, missed: spread 0.09"),
            "{}",
            e.summary
        );
    }

    #[test]
    fn a_squashed_or_scaled_fit_names_the_warp_bound() {
        let p = Params::default();
        let squashed = Warp {
            anisotropy: 9.0,
            ..FLAT
        };
        let e = explain(&id(vec![cand("a", "A", 300, 0.4, Some(squashed))]), &p);
        assert_eq!(e.verdict, "not_sure");
        let k = check(&e.closest[0], "warp_anisotropy");
        assert_eq!((k.passed, k.short_by), (false, Some(5.0)));
        assert!(check(&e.closest[0], "warp_scale").passed);

        let tiny = Warp { scale: 0.1, ..FLAT };
        let e = explain(&id(vec![cand("a", "A", 300, 0.4, Some(tiny))]), &p);
        let k = check(&e.closest[0], "warp_scale");
        assert!(!k.passed);
        assert_eq!(k.short_by, Some(round(MIN_SCALE - 0.1)));
        assert_eq!(k.needs, "1/6 to 6");
    }

    #[test]
    fn no_match_explains_the_closest_and_folds_and_missing_fits() {
        let p = Params::default();
        let folded = Warp {
            folds: true,
            scale: 0.0,
            scale_range: f64::INFINITY,
            anisotropy: f64::INFINITY,
        };
        let e = explain(
            &id(vec![
                cand("a", "A", 12, 0.06, Some(folded)),
                cand("b", "B", 3, 0.0, None),
            ]),
            &p,
        );
        assert_eq!(e.verdict, "no_match");
        let a = &e.closest[0];
        assert!(!a.plausible);
        assert_eq!(check(a, "inliers").short_by, Some(28.0));
        assert!(!check(a, "warp_folds").passed);
        // A fold has no meaningful scale: it isn't reported.
        assert!(a.match_checks.iter().all(|c| c.name != "warp_scale"));
        assert!(
            a.missed
                .contains(&"12 inliers, 28 short of the 40 a match needs".to_string())
        );
        assert!(
            a.missed
                .contains(&"the photo-wide fit folds the photo over".to_string())
        );
        let b = &e.closest[1];
        assert!(!check(b, "warp_fit").passed);
        assert!(
            e.summary
                .starts_with("No match: no reference was even plausible"),
            "{}",
            e.summary
        );
        assert!(
            e.summary.contains("The closest, a, missed"),
            "{}",
            e.summary
        );
    }

    #[test]
    fn closest_lists_one_reference_per_wall_up_to_three() {
        let p = Params::default();
        let e = explain(
            &id(vec![
                cand("a1", "A", 30, 0.1, Some(FLAT)),
                cand("a2", "A", 29, 0.1, Some(FLAT)),
                cand("b", "B", 25, 0.1, Some(FLAT)),
                cand("c", "C", 20, 0.1, Some(FLAT)),
                cand("d", "D", 18, 0.1, Some(FLAT)),
            ]),
            &p,
        );
        let refs: Vec<_> = e.closest.iter().map(|r| r.reference.as_str()).collect();
        assert_eq!(refs, ["a1", "b", "c"]);
        assert_eq!(e.references_compared, 5);
    }

    #[test]
    fn nothing_compared_says_why() {
        let p = Params::default();
        let mut none = id(vec![]);
        assert!(
            explain(&none, &p)
                .summary
                .contains("no reference photos with lines")
        );
        none.out_of_range = 4;
        none.fell_back = true;
        let e = explain(&none, &p);
        assert!(e.summary.contains("(4 were out of range)"), "{}", e.summary);
        assert!(
            e.summary.contains("far references were tried too"),
            "{}",
            e.summary
        );
        assert_eq!(e.closest, vec![]);
    }
}
