//! False-match evaluation for `identify`: how often it answers, and how often the
//! answer is right, on photos that show reference rock and on photos that don't.
//!
//! Query photos come from three places:
//! - **Reference photos, held out.** Each annotated reference is identified against
//!   the others. If another reference shares a climb with it, the answer should be
//!   one of those (a positive); if none does, any answer is wrong (a negative).
//! - **Reference photos, rock held out.** The same photo again with every reference
//!   that shares a climb with it removed too, so it shows real rock the index has
//!   never seen: a negative from the crag itself.
//! - **Labelled photos** (`labels.json`): field photos without lines, each listing
//!   the references whose rock it shows (empty for none).
//! - **Negative photos**: every JPEG in a folder, none of which shows reference rock
//!   (trees, other walls, unrelated scenes; `scripts/fetch_negatives.sh`).
//!
//! Every query runs the real `identify`, GPS prior and fall-back to every reference
//! included, so a negative is compared with each reference before it can be turned down.
//!
//! With `phone_features` (issue 151), each query also runs a second time with the
//! features a phone would have uploaded instead of the photo: `<sha256>.xfd` files
//! (`climbid_engine_extract::wire` bytes) that `crates/extract-wasm/bench/browser_extract.cjs`
//! writes by running the browser build as the identify page does. The report then
//! lists every query whose answer changed.

use crate::identify::{Identification, Index, Verdict, identify};
use crate::matcher::Extracted;
use crate::transfer::Params;
use anyhow::{Context, Result};
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::photo::PhotoFacts;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// `labels.json`: which references' rock each unannotated field photo shows.
#[derive(Debug, Default, Deserialize)]
pub struct Labels {
    #[serde(default)]
    pub photos: BTreeMap<String, Label>,
}

#[derive(Debug, Deserialize)]
pub struct Label {
    /// Reference ids whose rock this photo shows; empty when it shows none.
    pub shows: Vec<String>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    HeldOut,
    RockHeldOut,
    Labelled,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Answered with a reference that shows this rock.
    Right,
    /// Answered with a reference that doesn't.
    Wrong,
    /// Said "not sure", and the right reference is in the top 3.
    UnsureRightInTop3,
    /// Said "not sure", and the right reference is not in the top 3 (or there is none).
    Unsure,
    /// Said no match.
    Declined,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResult {
    pub query: String,
    pub source: Source,
    /// References that show this photo's rock; empty for a negative.
    pub expect: Vec<String>,
    pub verdict: Verdict,
    pub outcome: Outcome,
    pub identification: Identification,
    /// The same query with features read on the phone, when asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<PhoneResult>,
}

/// One query identified from the features a phone extracted.
#[derive(Debug, Clone, Serialize)]
pub struct PhoneResult {
    pub verdict: Verdict,
    pub outcome: Outcome,
    /// The best candidate's photo-wide inliers (0 for none), beside the server's.
    pub inliers: usize,
}

/// The features a phone extracted from the photo whose SHA-256 is `sha256`, from
/// `dir/<sha256>.xfd`.
pub fn phone_features(dir: &Path, sha256: &str) -> Result<Extracted> {
    let file = dir.join(format!("{sha256}.xfd"));
    let bytes = std::fs::read(&file).with_context(|| {
        format!(
            "reading {} (run crates/extract-wasm/bench/browser_extract.cjs on every query photo)",
            file.display()
        )
    })?;
    let f = climbid_engine_extract::wire::decode(&bytes)
        .with_context(|| format!("decoding {}", file.display()))?;
    Ok(Extracted::from_wire(f))
}

impl QueryResult {
    /// Whether features read on the phone gave another answer than the server's own.
    pub fn phone_differs(&self) -> bool {
        self.phone
            .as_ref()
            .is_some_and(|p| p.verdict != self.verdict)
    }

    pub fn positive(&self) -> bool {
        !self.expect.is_empty()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub references: usize,
    pub results: Vec<QueryResult>,
}

/// Runs every query. `negatives` is a folder of JPEGs that show no reference rock.
/// `phone`: a folder of features read on the phone, to run each query with too.
#[allow(clippy::too_many_arguments)]
pub fn run(
    index: &Index,
    photos: &Path,
    labels: &Labels,
    negatives: Option<&Path>,
    cache: &Path,
    radius_m: f64,
    p: &Params,
    phone: Option<&Path>,
) -> Result<Report> {
    let folder = Folder::open(photos)?;
    let climbs: BTreeMap<&str, BTreeSet<&str>> = index
        .references
        .iter()
        .map(|r| {
            let set = r
                .sidecar
                .lines
                .iter()
                .filter(|l| l.points.len() >= 2)
                .map(|l| l.climb_uuid.as_str())
                .collect();
            (r.id.as_str(), set)
        })
        .collect();
    let mut results = Vec::new();
    let mut run_one = |id: &str,
                       path: &Path,
                       source: Source,
                       exclude: Vec<&str>,
                       expect: Vec<String>|
     -> Result<()> {
        let facts =
            PhotoFacts::read(path).with_context(|| format!("reading {}", path.display()))?;
        let query = Extracted::cached(path, &facts.sha256, cache)?;
        let identification = identify(index, &query, facts.gps, &exclude, radius_m, p);
        let verdict = identification.verdict.clone();
        let outcome = outcome(&verdict, &expect);
        let phone = match phone {
            Some(dir) => {
                let q = phone_features(dir, &facts.sha256)?;
                let i = identify(index, &q, facts.gps, &exclude, radius_m, p);
                Some(PhoneResult {
                    outcome: self::outcome(&i.verdict, &expect),
                    inliers: i.candidates.first().map_or(0, |c| c.inliers),
                    verdict: i.verdict,
                })
            }
            None => None,
        };
        let same = match &phone {
            Some(ph) if ph.verdict == verdict => ", same on the phone",
            Some(_) => ", DIFFERENT on the phone",
            None => "",
        };
        eprintln!("  {id} ({source:?}): {outcome:?}{same}");
        results.push(QueryResult {
            query: id.to_string(),
            source,
            expect,
            verdict,
            outcome,
            identification,
            phone,
        });
        Ok(())
    };

    for r in &index.references {
        let path = &folder.photos[&r.id].path;
        let mine = &climbs[r.id.as_str()];
        let same: Vec<&str> = climbs
            .iter()
            .filter(|(other, set)| **other != r.id && !set.is_disjoint(mine))
            .map(|(other, _)| *other)
            .collect();
        run_one(
            &r.id,
            path,
            Source::HeldOut,
            vec![r.id.as_str()],
            same.iter().map(std::string::ToString::to_string).collect(),
        )?;
        if !same.is_empty() {
            let mut exclude = same.clone();
            exclude.push(&r.id);
            run_one(&r.id, path, Source::RockHeldOut, exclude, vec![])?;
        }
    }
    for (id, label) in &labels.photos {
        let Some(entry) = folder.photos.get(id) else {
            eprintln!("  {id}: labelled but not in the photo folder; skipped");
            continue;
        };
        run_one(
            id,
            &entry.path,
            Source::Labelled,
            vec![],
            label.shows.clone(),
        )?;
    }
    if let Some(dir) = negatives {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")
                })
            })
            .collect();
        files.sort();
        for path in files {
            let id = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            run_one(&id, &path, Source::Negative, vec![], vec![])?;
        }
    }
    Ok(Report {
        references: index.references.len(),
        results,
    })
}

fn outcome(v: &Verdict, expect: &[String]) -> Outcome {
    let ok = |r: &String| expect.contains(r);
    match v {
        Verdict::Match { reference } if ok(reference) => Outcome::Right,
        Verdict::Match { .. } => Outcome::Wrong,
        Verdict::Unsure { top } if top.iter().any(ok) => Outcome::UnsureRightInTop3,
        Verdict::Unsure { .. } => Outcome::Unsure,
        Verdict::NoMatch => Outcome::Declined,
    }
}

/// Counts for one group of queries.
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct Tally {
    pub queries: usize,
    pub right: usize,
    pub wrong: usize,
    pub unsure_right_in_top3: usize,
    pub unsure: usize,
    pub declined: usize,
}

impl Tally {
    pub fn of<'a>(rs: impl Iterator<Item = &'a QueryResult>) -> Self {
        let mut t = Self::default();
        for r in rs {
            t.queries += 1;
            match r.outcome {
                Outcome::Right => t.right += 1,
                Outcome::Wrong => t.wrong += 1,
                Outcome::UnsureRightInTop3 => t.unsure_right_in_top3 += 1,
                Outcome::Unsure => t.unsure += 1,
                Outcome::Declined => t.declined += 1,
            }
        }
        t
    }
    pub fn answered(&self) -> usize {
        self.right + self.wrong
    }
}

/// One point on the precision / answer-rate curve: what the old rule (answer whenever
/// the best reference has at least `min_inliers` photo-wide inliers) would have done.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct CurvePoint {
    pub min_inliers: usize,
    /// Positives answered, and how many of those were right.
    pub pos_answered: usize,
    pub pos_right: usize,
    /// Negatives answered (every one is a false match).
    pub neg_answered: usize,
}

/// Precision against answer rate for an inliers-only rule, from the candidates already
/// scored (no re-matching).
pub fn inlier_curve(report: &Report, thresholds: &[usize]) -> Vec<CurvePoint> {
    thresholds
        .iter()
        .map(|&t| {
            let mut c = CurvePoint {
                min_inliers: t,
                pos_answered: 0,
                pos_right: 0,
                neg_answered: 0,
            };
            for r in &report.results {
                let Some(best) = r.identification.candidates.first() else {
                    continue;
                };
                if best.inliers < t {
                    continue;
                }
                if r.positive() {
                    c.pos_answered += 1;
                    c.pos_right += usize::from(r.expect.contains(&best.reference));
                } else {
                    c.neg_answered += 1;
                }
            }
            c
        })
        .collect()
}

pub fn markdown(report: &Report) -> String {
    let pos: Vec<&QueryResult> = report.results.iter().filter(|r| r.positive()).collect();
    let neg: Vec<&QueryResult> = report.results.iter().filter(|r| !r.positive()).collect();
    let (tp, tn, all) = (
        Tally::of(pos.iter().copied()),
        Tally::of(neg.iter().copied()),
        Tally::of(report.results.iter()),
    );
    let pct = |a: usize, b: usize| {
        if b == 0 {
            "-".to_string()
        } else {
            format!("{:.0}%", 100.0 * a as f64 / b as f64)
        }
    };
    let mut s = String::new();
    s += "# Identify: false matches\n\n";
    let _ = write!(
        s,
        "{} references. {} queries: {} show reference rock, {} don't.\n\n",
        report.references,
        report.results.len(),
        pos.len(),
        neg.len()
    );
    s += "## With the current rules\n\n";
    let _ = writeln!(
        s,
        "- **Precision when answering:** {} ({} right of {} answers).",
        pct(all.right, all.answered()),
        all.right,
        all.answered()
    );
    let _ = writeln!(
        s,
        "- **Answer rate on reference rock:** {} ({} of {}). A further {} said \"not sure\" with the right wall in the top 3.",
        pct(tp.answered(), tp.queries),
        tp.answered(),
        tp.queries,
        tp.unsure_right_in_top3
    );
    let _ = write!(
        s,
        "- **False matches on other photos:** {} of {} ({} said \"not sure\", {} no match).\n\n",
        tn.wrong, tn.queries, tn.unsure, tn.declined
    );
    s += "| Queries | Count | Right | Wrong | Not sure, right in top 3 | Not sure | No match |\n";
    s += "| --- | --- | --- | --- | --- | --- | --- |\n";
    let row = |name: &str, t: Tally| {
        format!(
            "| {name} | {} | {} | {} | {} | {} | {} |\n",
            t.queries, t.right, t.wrong, t.unsure_right_in_top3, t.unsure, t.declined
        )
    };
    s += &row("Show reference rock", tp);
    for src in [
        Source::HeldOut,
        Source::RockHeldOut,
        Source::Labelled,
        Source::Negative,
    ] {
        let t = Tally::of(neg.iter().copied().filter(|r| r.source == src));
        if t.queries > 0 {
            s += &row(&format!("No reference rock: {}", source_name(src)), t);
        }
    }
    let (n, max_inl, max_spread, max_ratio) = chance_ceiling(report);
    let _ = write!(
        s,
        "\n## How strong chance agreement gets\n\nAcross {n} query and reference pairs that show different rock, the most photo-wide inliers was **{max_inl}** (a match needs {}), the widest spread {max_spread:.2} (a match needs {:.2}) and the highest inlier ratio {max_ratio:.2} (among pairs with 50 or more tentative matches; a match or \"not sure\" needs {:.2}). A pair counts once even when its query ran twice.\n",
        Params::default().min_global,
        Params::default().min_spread,
        Params::default().min_ratio,
    );
    s += &phone_section(report);
    s += "\n## Inliers alone\n\n";
    s += "What answering on the best reference's photo-wide inlier count alone would do (the rule before this report: 40).\n\n";
    s += "| Min inliers | Positives answered | Precision on positives | Negatives answered |\n";
    s += "| --- | --- | --- | --- |\n";
    for c in inlier_curve(report, &[10, 15, 20, 25, 30, 40, 60, 80, 120]) {
        let _ = writeln!(
            s,
            "| {} | {} of {} | {} | {} of {} |",
            c.min_inliers,
            c.pos_answered,
            pos.len(),
            pct(c.pos_right, c.pos_answered),
            c.neg_answered,
            neg.len()
        );
    }
    s += "\n## Every query\n\n";
    s += "Best candidate first. Spread is the share of an 8 x 8 grid the inliers cover (the smaller of the two photos); scale, range and stretch describe the photo-wide homography.\n\n";
    s += "| Query | Source | Shows | Outcome | Best | Inliers | Ratio | Spread | Scale | Range | Stretch | Folds | 2nd (other rock) |\n";
    s += "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n";
    for r in &report.results {
        let c = r.identification.candidates.first();
        let second = r
            .identification
            .candidates
            .iter()
            .skip(1)
            .find(|x| c.is_none_or(|b| x.area_uuid != b.area_uuid || x.area_uuid.is_none()))
            .map_or("-".into(), |x| x.inliers.to_string());
        let w = c.and_then(|c| c.warp);
        let _ = writeln!(
            s,
            "| {} | {} | {} | {:?} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            short(&r.query),
            source_name(r.source),
            if r.expect.is_empty() {
                "none".to_string()
            } else {
                r.expect
                    .iter()
                    .map(|e| short(e))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            r.outcome,
            c.map_or("-".into(), |c| short(&c.reference)),
            c.map_or(0, |c| c.inliers),
            c.map_or("-".into(), |c| format!("{:.2}", c.inlier_ratio)),
            c.map_or("-".into(), |c| format!("{:.2}", c.spread)),
            w.map_or("-".into(), |w| format!("{:.2}", w.scale)),
            w.map_or("-".into(), |w| format!("{:.2}", w.scale_range)),
            w.map_or("-".into(), |w| format!("{:.2}", w.anisotropy)),
            w.map_or("-", |w| if w.folds { "yes" } else { "no" }),
            second,
        );
    }
    s
}

/// "Features read on the phone": how many answers stayed the same, and each one
/// that didn't. Empty when the run had no phone features.
pub fn phone_section(report: &Report) -> String {
    let checked: Vec<&QueryResult> = report
        .results
        .iter()
        .filter(|r| r.phone.is_some())
        .collect();
    if checked.is_empty() {
        return String::new();
    }
    let differ: Vec<&QueryResult> = checked
        .iter()
        .copied()
        .filter(|r| r.phone_differs())
        .collect();
    let mut s = String::from("\n## Features read on the phone\n\n");
    let _ = writeln!(
        s,
        "Each query again with the features the identify page reads in the browser and uploads instead of the photo. **{} of {}** gave the same answer as the server's own extraction.",
        checked.len() - differ.len(),
        checked.len()
    );
    if differ.is_empty() {
        return s;
    }
    s += "\n| Query | Source | Server | Inliers | Phone | Inliers |\n| --- | --- | --- | --- | --- | --- |\n";
    for r in differ {
        let ph = r.phone.as_ref().expect("checked");
        let _ = writeln!(
            s,
            "| {} | {} | {:?} | {} | {:?} | {} |",
            short(&r.query),
            source_name(r.source),
            r.outcome,
            r.identification.candidates.first().map_or(0, |c| c.inliers),
            ph.outcome,
            ph.inliers,
        );
    }
    s
}

/// Pairs (query, reference) where the reference doesn't show the query's rock: how
/// many, and the most inliers, spread and inlier ratio any of them reached. Ratios
/// only count from 50 tentative matches up, where they mean something.
pub fn chance_ceiling(report: &Report) -> (usize, usize, f64, f64) {
    let mut seen = BTreeSet::new();
    let (mut inl, mut spread, mut ratio) = (0, 0.0f64, 0.0f64);
    for r in &report.results {
        for c in &r.identification.candidates {
            if r.expect.contains(&c.reference) || !seen.insert((&r.query, &c.reference)) {
                continue;
            }
            inl = inl.max(c.inliers);
            spread = spread.max(c.spread);
            if c.matches >= 50 {
                ratio = ratio.max(c.inlier_ratio);
            }
        }
    }
    (seen.len(), inl, spread, ratio)
}

fn source_name(s: Source) -> &'static str {
    match s {
        Source::HeldOut => "reference, held out",
        Source::RockHeldOut => "reference, rock held out",
        Source::Labelled => "labelled field photo",
        Source::Negative => "negative photo",
    }
}

/// `6cf86e8a-f7a8-…_1796233469412` -> `6cf86e8a_1796233469412`.
fn short(id: &str) -> String {
    match (id.split('-').next(), id.rsplit('_').next()) {
        (Some(a), Some(b)) if id.contains('_') && a.len() == 8 => format!("{a}_{b}"),
        _ => id.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(query: &str, verdict: Verdict, phone: Option<Verdict>) -> QueryResult {
        let expect = vec!["wall".to_string()];
        QueryResult {
            query: query.into(),
            source: Source::HeldOut,
            outcome: outcome(&verdict, &expect),
            phone: phone.map(|v| PhoneResult {
                outcome: outcome(&v, &expect),
                inliers: 7,
                verdict: v,
            }),
            identification: Identification {
                gps: None,
                candidates: vec![],
                out_of_range: 0,
                fell_back: false,
                verdict: verdict.clone(),
                lines: vec![],
                crop: None,
            },
            expect,
            verdict,
        }
    }

    fn matched() -> Verdict {
        Verdict::Match {
            reference: "wall".into(),
        }
    }

    #[test]
    fn no_phone_features_means_no_section() {
        let report = Report {
            references: 1,
            results: vec![result("a", matched(), None)],
        };
        assert_eq!(phone_section(&report), "");
        assert!(!report.results[0].phone_differs());
        assert!(!markdown(&report).contains("read on the phone"));
    }

    #[test]
    fn the_section_counts_the_same_answers_and_lists_the_rest() {
        let report = Report {
            references: 1,
            results: vec![
                result("same-match", matched(), Some(matched())),
                result("same-none", Verdict::NoMatch, Some(Verdict::NoMatch)),
                result("changed", matched(), Some(Verdict::NoMatch)),
            ],
        };
        let s = phone_section(&report);
        assert!(s.contains("**2 of 3** gave the same answer"), "{s}");
        assert!(
            s.contains("| changed | reference, held out | Right | 0 | Declined | 7 |"),
            "{s}"
        );
        assert!(!s.contains("same-match"), "{s}");
        assert!(markdown(&report).contains("## Features read on the phone"));
    }

    #[test]
    fn all_the_same_lists_nothing() {
        let report = Report {
            references: 1,
            results: vec![result("a", matched(), Some(matched()))],
        };
        let s = phone_section(&report);
        assert!(s.contains("**1 of 1**"), "{s}");
        assert!(!s.contains("| Query |"), "{s}");
    }

    #[test]
    fn phone_features_are_read_by_the_photos_hash_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let err = |sha: &str| format!("{:#}", phone_features(dir.path(), sha).err().unwrap());
        let missing = err("abc");
        assert!(
            missing.contains("abc.xfd") && missing.contains("browser_extract.cjs"),
            "{missing}"
        );
        std::fs::write(dir.path().join("bad.xfd"), b"nope").unwrap();
        assert!(err("bad").contains("decoding"));
        let empty = climbid_engine_extract::wire::encode(320, 240, 320, 240, &[]).unwrap();
        std::fs::write(dir.path().join("ok.xfd"), empty).unwrap();
        let x = phone_features(dir.path(), "ok").unwrap();
        assert_eq!(x.len(), 0);
    }
}
