//! The headline numbers of an `eval-identify` run, and how they moved since
//! the newest report in `eval/`.
//!
//! A fresh run is summed from its results; an older report is read back from
//! its markdown (the only form kept), from the lines `eval_identify::markdown`
//! writes. A test checks the two agree on the same run.

use climbid_engine_matcher::eval_identify::{Report, Tally, chance_ceiling};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
pub struct Summary {
    pub references: usize,
    pub queries: usize,
    /// Answers (matches) that named a reference showing the photo's rock.
    pub right: usize,
    pub answers: usize,
    /// `right` over `answers`; None with no answers.
    pub precision: Option<f64>,
    /// Photos of reference rock, and how many got an answer.
    pub positives: usize,
    pub positives_answered: usize,
    /// `positives_answered` over `positives`; None with no positives.
    pub answer_rate: Option<f64>,
    /// "Not sure" answers on reference rock with the right wall in the top 3.
    pub unsure_right_in_top3: usize,
    /// Photos of other rock, and how many got a (wrong) answer.
    pub negatives: usize,
    pub false_matches: usize,
    /// The strongest agreement between photos of different rock.
    pub chance_max_inliers: usize,
    pub chance_max_spread: f64,
    pub chance_max_ratio: f64,
}

fn rate(a: usize, b: usize) -> Option<f64> {
    (b > 0).then(|| (a as f64 / b as f64 * 1000.0).round() / 1000.0)
}

impl Summary {
    pub fn of(report: &Report) -> Self {
        let all = Tally::of(report.results.iter());
        let pos = Tally::of(report.results.iter().filter(|r| r.positive()));
        let neg = Tally::of(report.results.iter().filter(|r| !r.positive()));
        let (_, max_inl, max_spread, max_ratio) = chance_ceiling(report);
        Self {
            references: report.references,
            queries: report.results.len(),
            right: all.right,
            answers: all.answered(),
            precision: rate(all.right, all.answered()),
            positives: pos.queries,
            positives_answered: pos.answered(),
            answer_rate: rate(pos.answered(), pos.queries),
            unsure_right_in_top3: pos.unsure_right_in_top3,
            negatives: neg.queries,
            false_matches: neg.wrong,
            chance_max_inliers: max_inl,
            chance_max_spread: (max_spread * 100.0).round() / 100.0,
            chance_max_ratio: (max_ratio * 100.0).round() / 100.0,
        }
    }

    /// Reads the numbers back from a report's markdown. None when it doesn't
    /// have the headline lines (not an `eval-identify` report).
    pub fn parse(md: &str) -> Option<Self> {
        let line = |start: &str| md.lines().find(|l| l.trim_start().starts_with(start));
        // "11 references. 48 queries: 12 show reference rock, 36 don't."
        let head = md
            .lines()
            .find(|l| l.contains(" references. ") && l.contains(" queries: "))?;
        let n = numbers(head);
        let [references, queries, positives, negatives] =
            [*n.first()?, *n.get(1)?, *n.get(2)?, *n.get(3)?].map(|v| v as usize);
        // "- **Precision when answering:** 100% (7 right of 7 answers)."
        let p = numbers(line("- **Precision when answering:**")?.split_once('(')?.1);
        let (right, answers) = (*p.first()? as usize, *p.get(1)? as usize);
        // "... 58% (7 of 12). A further 1 said ..."
        let a = numbers(
            line("- **Answer rate on reference rock:**")?
                .split_once('(')?
                .1,
        );
        // "- **False matches on other photos:** 0 of 36 (0 said ...)"
        let f = numbers(
            line("- **False matches on other photos:**")?
                .split_once(":**")?
                .1,
        );
        // "... inliers was **10** (a match needs 40), the widest spread 0.11 (a match needs
        // 0.15) and the highest inlier ratio 0.17 (...)"
        let chance = line("Across ")?;
        let inl = numbers(chance.split_once("inliers was")?.1);
        let spread = numbers(chance.split_once("widest spread")?.1);
        let ratio = numbers(chance.split_once("inlier ratio")?.1);
        Some(Self {
            references,
            queries,
            right,
            answers,
            precision: rate(right, answers),
            positives,
            positives_answered: *a.first()? as usize,
            answer_rate: rate(*a.first()? as usize, positives),
            unsure_right_in_top3: *a.get(2)? as usize,
            negatives,
            false_matches: *f.first()? as usize,
            chance_max_inliers: *inl.first()? as usize,
            chance_max_spread: *spread.first()?,
            chance_max_ratio: *ratio.first()?,
        })
    }
}

/// Every number in `s`, in order ("0.11", "393", "58" from "58%").
fn numbers(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || (ch == '.' && !cur.is_empty() && !cur.contains('.')) {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(v) = cur.trim_end_matches('.').parse() {
                out.push(v);
            }
            cur.clear();
        }
    }
    out
}

/// How the numbers moved from `before` to `now` (now minus before).
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Diff {
    pub precision: Option<f64>,
    pub answer_rate: Option<f64>,
    pub false_matches: i64,
    pub chance_max_inliers: i64,
    pub references: i64,
    pub queries: i64,
    /// In words: what got better or worse.
    pub summary: String,
}

pub fn diff(before: &Summary, now: &Summary) -> Diff {
    let d =
        |a: Option<f64>, b: Option<f64>| a.zip(b).map(|(a, b)| ((b - a) * 1000.0).round() / 1000.0);
    let signed = |a: usize, b: usize| b as i64 - a as i64;
    let precision = d(before.precision, now.precision);
    let answer_rate = d(before.answer_rate, now.answer_rate);
    let false_matches = signed(before.false_matches, now.false_matches);
    let mut words = Vec::new();
    let pct = |v: f64| format!("{:+.1} points", v * 100.0);
    match precision {
        Some(v) if v != 0.0 => words.push(format!("precision when answering {}", pct(v))),
        _ => {}
    }
    match answer_rate {
        Some(v) if v != 0.0 => words.push(format!("answer rate on reference rock {}", pct(v))),
        _ => {}
    }
    if false_matches != 0 {
        words.push(format!("false matches {false_matches:+}"));
    }
    let summary = if words.is_empty() {
        "No change in precision, answer rate or false matches.".into()
    } else {
        let mut s = words.join(", ");
        s.push('.');
        let mut c = s.chars();
        c.next()
            .map_or(s.clone(), |f| f.to_uppercase().chain(c).collect())
    };
    Diff {
        precision,
        answer_rate,
        false_matches,
        chance_max_inliers: signed(before.chance_max_inliers, now.chance_max_inliers),
        references: signed(before.references, now.references),
        queries: signed(before.queries, now.queries),
        summary,
    }
}

/// The newest `report-*.md` in `dir` (by name: they're dated), if any.
pub fn latest_report(dir: &Path) -> Option<PathBuf> {
    let mut reports: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with("report-")
                    && Path::new(n)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            })
        })
        .collect();
    reports.sort();
    reports.pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checked-in report: the format `eval-identify` writes.
    const REPORT: &str = include_str!("../../../eval/report-2026-12-03.md");

    #[test]
    fn reads_the_checked_in_report() {
        let s = Summary::parse(REPORT).unwrap();
        assert_eq!(s.references, 11);
        assert_eq!(s.queries, 48);
        assert_eq!((s.right, s.answers, s.precision), (7, 7, Some(1.0)));
        assert_eq!((s.positives_answered, s.positives), (7, 12));
        assert_eq!(s.answer_rate, Some(0.583));
        assert_eq!(s.unsure_right_in_top3, 1);
        assert_eq!((s.false_matches, s.negatives), (0, 36));
        assert_eq!(s.chance_max_inliers, 10);
        assert!((s.chance_max_spread - 0.11).abs() < 1e-9);
        assert!((s.chance_max_ratio - 0.17).abs() < 1e-9);
    }

    #[test]
    fn a_fresh_run_and_its_markdown_agree() {
        use climbid_engine_matcher::eval_identify::{QueryResult, Source, markdown};
        use climbid_engine_matcher::identify::{Candidate, Identification, Verdict};
        let cand = |reference: &str, inliers: usize, spread: f64| Candidate {
            reference: reference.into(),
            distance_m: None,
            matches: 200,
            inliers,
            inlier_ratio: inliers as f64 / 200.0,
            spread,
            warp: None,
            same_rock: inliers >= 40,
            area_uuid: None,
            centre: None,
            scale: 1.0,
        };
        let q = |query: &str, source, expect: &[&str], verdict: Verdict, c: Vec<Candidate>| {
            let expect: Vec<String> = expect.iter().map(|e| (*e).to_string()).collect();
            let outcome = match (&verdict, expect.is_empty()) {
                (Verdict::Match { reference }, _) if expect.contains(reference) => {
                    climbid_engine_matcher::eval_identify::Outcome::Right
                }
                (Verdict::Match { .. }, _) => climbid_engine_matcher::eval_identify::Outcome::Wrong,
                (Verdict::Unsure { .. }, false) => {
                    climbid_engine_matcher::eval_identify::Outcome::UnsureRightInTop3
                }
                _ => climbid_engine_matcher::eval_identify::Outcome::Declined,
            };
            QueryResult {
                query: query.into(),
                source,
                expect,
                verdict: verdict.clone(),
                outcome,
                identification: Identification {
                    gps: None,
                    candidates: c,
                    out_of_range: 0,
                    fell_back: false,
                    verdict,
                    lines: vec![],
                    crop: None,
                },
                phone: None,
            }
        };
        let m = |r: &str| Verdict::Match {
            reference: r.into(),
        };
        let report = Report {
            references: 3,
            results: vec![
                q(
                    "a",
                    Source::HeldOut,
                    &["b"],
                    m("b"),
                    vec![cand("b", 300, 0.4), cand("c", 9, 0.07)],
                ),
                q(
                    "b",
                    Source::HeldOut,
                    &["a"],
                    m("c"),
                    vec![cand("c", 80, 0.3)],
                ),
                q(
                    "c",
                    Source::HeldOut,
                    &["a"],
                    Verdict::Unsure {
                        top: vec!["a".into()],
                    },
                    vec![cand("a", 20, 0.1)],
                ),
                q(
                    "n1",
                    Source::Negative,
                    &[],
                    Verdict::NoMatch,
                    vec![cand("a", 12, 0.12)],
                ),
                q(
                    "n2",
                    Source::Negative,
                    &[],
                    m("a"),
                    vec![cand("a", 45, 0.2)],
                ),
            ],
        };
        let fresh = Summary::of(&report);
        assert_eq!(Summary::parse(&markdown(&report)), Some(fresh.clone()));
        assert_eq!((fresh.right, fresh.answers), (1, 3));
        assert_eq!((fresh.positives_answered, fresh.positives), (2, 3));
        assert_eq!(fresh.unsure_right_in_top3, 1);
        assert_eq!((fresh.false_matches, fresh.negatives), (1, 2));
        assert_eq!(fresh.chance_max_inliers, 80);
    }

    #[test]
    fn something_else_is_not_a_report() {
        assert_eq!(Summary::parse("# Notes\n\nNothing here."), None);
        assert_eq!(Summary::parse(""), None);
    }

    #[test]
    fn numbers_reads_integers_decimals_and_percentages() {
        assert_eq!(
            numbers("58% (7 of 12). A further 1 said"),
            [58.0, 7.0, 12.0, 1.0]
        );
        assert_eq!(numbers("spread 0.11 (a match needs 0.15)."), [0.11, 0.15]);
        assert_eq!(numbers("**10** (needs 40)"), [10.0, 40.0]);
        assert_eq!(numbers("none"), Vec::<f64>::new());
    }

    #[test]
    fn diff_says_what_moved() {
        let before = Summary::parse(REPORT).unwrap();
        let same = diff(&before, &before);
        assert_eq!(same.precision, Some(0.0));
        assert_eq!(same.false_matches, 0);
        assert_eq!(
            same.summary,
            "No change in precision, answer rate or false matches."
        );

        let now = Summary {
            right: 9,
            answers: 10,
            precision: rate(9, 10),
            positives_answered: 10,
            answer_rate: rate(10, 12),
            false_matches: 1,
            chance_max_inliers: 14,
            ..before.clone()
        };
        let d = diff(&before, &now);
        assert_eq!(d.precision, Some(-0.1));
        assert_eq!(d.answer_rate, Some(0.25));
        assert_eq!(d.false_matches, 1);
        assert_eq!(d.chance_max_inliers, 4);
        assert_eq!(
            d.summary,
            "Precision when answering -10.0 points, answer rate on reference rock +25.0 points, false matches +1."
        );
        // No answers before: no precision to compare.
        let empty = Summary::default();
        assert_eq!(diff(&empty, &now).precision, None);
    }

    #[test]
    fn latest_report_picks_the_newest_dated_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(latest_report(dir.path()), None);
        for f in [
            "report-2026-12-03.md",
            "report-2026-12-10.md",
            "labels.json",
            "notes.md",
        ] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        assert_eq!(
            latest_report(dir.path()).unwrap().file_name().unwrap(),
            "report-2026-12-10.md"
        );
        assert_eq!(latest_report(&dir.path().join("missing")), None);
    }
}
