//! Identify a wall from one photo: match it against the annotated reference photos
//! taken nearby, and draw their route lines onto it.

#[cfg(feature = "native")]
use crate::eval::draw_overlay;
use crate::matcher::{Extracted, prescreen};
use crate::transfer::{PairGeometry, Params, Projected, Tier, project_line};
#[cfg(feature = "native")]
use anyhow::{Context, Result};
#[cfg(feature = "native")]
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::format::{Line, Role, Sidecar};
use climbid_engine_topo::geo::metres;
#[cfg(feature = "native")]
use climbid_engine_topo::photo::PhotoFacts;
#[cfg(feature = "native")]
use climbid_engine_topo::store::Store;
use serde::Serialize;
use std::fmt::Write as _;
#[cfg(feature = "native")]
use std::path::Path;

/// Reference photos farther than this from the query's GPS are skipped. Phone GPS
/// under a cliff is often off by 50 m or more, so this is generous.
pub const RADIUS_M: f64 = 150.0;
/// Lines come from at most this many matching references.
pub const MAX_SOURCES: usize = 3;
/// When nothing near the GPS fix verifies, at most this many of the far references
/// are compared in full: the ones [`prescreen`] finds most alike. Keeps a no-match,
/// the common answer at a new crag, from costing a full match against every
/// reference in the set.
pub const FALLBACK_MAX: usize = 20;
/// Each reference is also held shrunk to these sizes (of its working size), for a
/// photo taken from farther back than the reference was, where the wall shows
/// smaller. `XFeat` finds features at one scale, so below about 0.6 of the
/// reference's size matching fails, sooner when close rock in front (a boulder)
/// takes keypoints from the wall. Only compared when the photo as taken matches
/// nothing (see [`identify_with`]), so close photos cost what they did.
pub const SCALES: [f64; 2] = [0.7, 0.5];

pub struct Reference {
    pub id: String,
    pub sidecar: Sidecar,
    pub features: Extracted,
    /// The same photo's features shrunk to each of [`SCALES`] (rock mask applied),
    /// in that order. Empty where they weren't made (some tests, older bundles).
    pub scaled: Vec<Extracted>,
}

/// Every reference photo that [`Reference::counts`], with its features.
#[derive(Default)]
pub struct Index {
    pub references: Vec<Reference>,
}

impl Index {
    #[cfg(feature = "native")]
    /// Loads references from a photo folder and its sidecars (an annotations
    /// database, or a folder of them). Features are read from (or written to)
    /// `cache`, keyed by each photo's hash.
    pub fn build(photos: &Path, annotations: &Path, cache: &Path) -> Result<Self> {
        Self::build_from(
            &Folder::open(photos)?,
            &Store::open_any(annotations)?,
            cache,
        )
    }

    #[cfg(feature = "native")]
    /// Like [`Index::build`], over an already opened (possibly merged) folder.
    pub fn build_from(folder: &Folder, store: &Store, cache: &Path) -> Result<Self> {
        let mut references = Vec::new();
        for (id, entry) in &folder.photos {
            let Some(sidecar) = store.sidecar(id)? else {
                continue;
            };
            if let Some(r) = Reference::load(id, &entry.path, sidecar, cache)? {
                references.push(r);
            }
        }
        Ok(Self { references })
    }

    /// Heap bytes held by the references' features, for logging how close the index is
    /// to the server's memory cap.
    pub fn feature_bytes(&self) -> usize {
        self.references
            .iter()
            .map(|r| r.features.feature_bytes())
            .sum()
    }

    /// Puts `reference` in place of the one with its id, or removes that id when
    /// `reference` is None. Returns whether anything changed.
    pub fn replace(&mut self, id: &str, reference: Option<Reference>) -> bool {
        let at = self.references.iter().position(|r| r.id == id);
        match (at, reference) {
            (Some(i), Some(r)) => {
                self.references[i] = r;
                true
            }
            (None, Some(r)) => {
                self.references.push(r);
                true
            }
            (Some(i), None) => {
                self.references.remove(i);
                true
            }
            (None, None) => false,
        }
    }
}

impl Reference {
    #[cfg(feature = "native")]
    /// The reference for one photo and its sidecar, or None when the sidecar
    /// doesn't make it one (see [`Reference::counts`]). Features are read from
    /// (or written to) `cache`, keyed by the photo's hash.
    pub fn load(id: &str, photo: &Path, sidecar: Sidecar, cache: &Path) -> Result<Option<Self>> {
        if !Self::counts(&sidecar) {
            return Ok(None);
        }
        let sha = match &sidecar.photo.sha256 {
            Some(s) => s.clone(),
            None => PhotoFacts::read(photo)?.sha256,
        };
        let (mut features, mut scaled) = Extracted::cached_scales(photo, &sha, cache, &SCALES)?;
        // Matches on trees, sky or the talus say nothing about the wall.
        if let Some(mask) = sidecar.rock_mask.as_ref().filter(|m| m.len() >= 3) {
            features.retain(|p| inside(p, mask));
            for s in &mut scaled {
                s.retain(|p| inside(p, mask));
            }
        }
        Ok(Some(Self {
            id: id.to_string(),
            sidecar,
            features,
            scaled,
        }))
    }
}

impl Reference {
    /// Whether a photo with this sidecar is matched against: a reference photo
    /// with a drawn line or pin, or a photo of a boulder, which counts before
    /// any of its problems is marked so identify can still name the boulder.
    pub fn counts(sidecar: &Sidecar) -> bool {
        sidecar.photo.role == Role::Reference
            && (sidecar.photo.boulder || sidecar.lines.iter().any(Line::is_drawn))
    }
}

/// Even-odd point-in-polygon test.
pub fn inside(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut odd = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            odd = !odd;
        }
        j = i;
    }
    odd
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub reference: String,
    /// Metres between the two photos' GPS fixes, when both have one.
    pub distance_m: Option<f64>,
    pub matches: usize,
    pub inliers: usize,
    /// Inliers over tentative matches.
    pub inlier_ratio: f64,
    /// Share of an 8 x 8 grid covered by inliers, the smaller of the two photos.
    pub spread: f64,
    /// How the photo-wide fit moves the reference frame, when there is one.
    pub warp: Option<crate::homography::Warp>,
    pub same_rock: bool,
    /// `OpenBeta` area the reference photo was tagged with, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_uuid: Option<String>,
    /// Where the reference photo's centre lands in this photo, as fractions
    /// (outside 0..1 when off it), when there is a fit. Says which way to turn
    /// for a "not sure" wall (see [`crate::answer::retake_hint`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub centre: Option<[f64; 2]>,
    /// Size of the reference copy compared, against its working size: 1 for the
    /// photo itself, else one of [`SCALES`] (the photo was taken from farther back).
    #[serde(skip_serializing_if = "is_one")]
    pub scale: f64,
}

#[allow(clippy::trivially_copy_pass_by_ref, clippy::float_cmp)]
fn is_one(v: &f64) -> bool {
    *v == 1.0
}

impl Candidate {
    /// Strong enough to answer with and to draw lines from: enough inliers, spread
    /// across both photos, and a homography two views of one wall can have.
    pub fn verified(&self, p: &Params) -> bool {
        self.same_rock
            && self.inlier_ratio >= p.min_ratio
            && self.spread >= p.min_spread
            && self.warp.is_some_and(|w| w.plausible())
    }

    /// Worth naming in a "not sure" answer.
    pub fn plausible(&self, p: &Params) -> bool {
        self.inliers >= p.min_unsure
            && self.inlier_ratio >= p.min_ratio
            && self.warp.is_some_and(|w| !w.folds)
    }

    /// The wall this reference shows: its `OpenBeta` area, or the photo when untagged.
    pub fn wall(&self) -> &str {
        self.area_uuid.as_deref().unwrap_or(&self.reference)
    }
}

/// What identify concludes.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verdict {
    /// The photo shows this reference's rock; its lines are drawn.
    Match {
        reference: String,
    },
    /// Something matched, but not well enough to draw lines: up to three references,
    /// one per wall, best first.
    Unsure {
        top: Vec<String>,
    },
    NoMatch,
}

/// A match whose best spread is under this many times `Params::min_spread` is a
/// new view of the wall (see [`Identification::new_view`]). A guess, not yet
/// calibrated on field photos: at the default 0.15, under 0.30 of the grid.
pub const NEW_VIEW_SPREAD: f64 = 2.0;

/// At most this many walls in a "not sure" answer.
pub const UNSURE_TOP: usize = 3;

#[derive(Debug, Clone, Serialize)]
pub struct IdentifiedLine {
    /// The reference photo the line was carried over from.
    pub reference: String,
    #[serde(flatten)]
    pub line: Projected,
}

#[derive(Debug, Clone, Serialize)]
pub struct Identification {
    /// The query's GPS, if it had a fix.
    pub gps: Option<[f64; 2]>,
    /// References within range, best match first.
    pub candidates: Vec<Candidate>,
    /// References too far away that were not compared.
    pub out_of_range: usize,
    /// Nothing near the GPS fix matched, so far references were compared too: all of
    /// them, or the [`FALLBACK_MAX`] that look most alike when there are more.
    pub fell_back: bool,
    pub verdict: Verdict,
    /// One line per climb, from the best-matching references that pass the checks.
    /// Empty unless the verdict is a match. Fractions of the whole photo.
    pub lines: Vec<IdentifiedLine>,
    /// The crop that matched, as fractions `[x, y, w, h]` of the photo, when
    /// the answer came from [`identify_crops`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<[f64; 4]>,
}

impl Identification {
    pub fn matched(&self) -> bool {
        matches!(self.verdict, Verdict::Match { .. })
    }

    /// A match that only just verified: every reference that verified has its
    /// inliers on less than [`NEW_VIEW_SPREAD`] times the spread a match needs.
    /// The photo shows the wall from an angle, or in a light, that the reference
    /// photos barely cover, so it would make a useful reference photo itself.
    pub fn new_view(&self, p: &Params) -> bool {
        let mut verified = self.candidates.iter().filter(|c| c.verified(p)).peekable();
        self.matched()
            && verified.peek().is_some()
            && verified.all(|c| c.spread < NEW_VIEW_SPREAD * p.min_spread)
    }

    /// The reference matched, when the verdict is a match.
    pub fn best(&self) -> Option<&Candidate> {
        match &self.verdict {
            Verdict::Match { reference } => {
                self.candidates.iter().find(|c| &c.reference == reference)
            }
            _ => None,
        }
    }

    /// The references named in a "not sure" verdict, best first.
    pub fn unsure_top(&self) -> Vec<&Candidate> {
        match &self.verdict {
            Verdict::Unsure { top } => top
                .iter()
                .filter_map(|r| self.candidates.iter().find(|c| &c.reference == r))
                .collect(),
            _ => vec![],
        }
    }
}

/// Decides from candidates sorted best first.
pub fn decide(candidates: &[Candidate], p: &Params) -> Verdict {
    if let Some(best) = candidates.iter().find(|c| c.verified(p)) {
        return Verdict::Match {
            reference: best.reference.clone(),
        };
    }
    let mut walls: Vec<&str> = Vec::new();
    let mut top = Vec::new();
    for c in candidates.iter().filter(|c| c.plausible(p)) {
        if walls.contains(&c.wall()) {
            continue;
        }
        walls.push(c.wall());
        top.push(c.reference.clone());
        if top.len() == UNSURE_TOP {
            break;
        }
    }
    if top.is_empty() {
        Verdict::NoMatch
    } else {
        Verdict::Unsure { top }
    }
}

/// Matches `query` against the references near `gps`, skipping any whose id is in
/// `exclude`, and carries their lines over.
pub fn identify(
    index: &Index,
    query: &Extracted,
    gps: Option<[f64; 2]>,
    exclude: &[&str],
    radius_m: f64,
    p: &Params,
) -> Identification {
    identify_with(index, query, gps, exclude, radius_m, p, &|_, _| true)
}

/// As [`identify`], carrying over only the reference lines `use_line` accepts
/// (the verdict still weighs every reference). Pre-filling a new reference photo
/// skips lines that are themselves unchecked guesses.
pub fn identify_with(
    index: &Index,
    query: &Extracted,
    gps: Option<[f64; 2]>,
    exclude: &[&str],
    radius_m: f64,
    p: &Params,
    use_line: &dyn Fn(&Reference, &Line) -> bool,
) -> Identification {
    identify_inner(index, query, gps, exclude, radius_m, p, use_line, true)
}

/// At most this many crops in one [`identify_crops`].
pub const MAX_CROPS: usize = 4;

/// A zoomed-in part of the climber's photo, read at full resolution: its
/// features, and where it lies in the photo as fractions `[x, y, w, h]`.
pub struct Crop {
    pub features: Extracted,
    pub rect: [f64; 4],
}

impl Crop {
    /// Whether `rect` is a part of the photo: inside it, and not empty.
    pub fn valid_rect(rect: [f64; 4]) -> bool {
        let [x, y, w, h] = rect;
        rect.iter().all(|v| v.is_finite())
            && x >= 0.0
            && y >= 0.0
            && w > 0.01
            && h > 0.01
            && x + w <= 1.0 + 1e-6
            && y + h <= 1.0 + 1e-6
    }
}

/// Looks closer at a photo that matched nothing as taken: identifies each
/// crop in turn (references near `gps` only, with their shrunk copies) and
/// answers with the first that matches, its lines carried into fractions of
/// the whole photo. A wall far away fills few pixels of a photo shrunk to the
/// working size, so a crop read at full resolution shows it larger and
/// sharper, and without the foreground taking its keypoints.
///
/// Short of a match it answers no match, never "not sure": several crops give
/// chance agreement several chances, and the photo as taken already had its
/// own "not sure". Candidates from every crop are listed, best first.
pub fn identify_crops(
    index: &Index,
    crops: &[Crop],
    gps: Option<[f64; 2]>,
    exclude: &[&str],
    radius_m: f64,
    p: &Params,
) -> Identification {
    let mut candidates = Vec::new();
    let mut out_of_range = 0;
    for crop in crops.iter().take(MAX_CROPS) {
        let mut id = identify_inner(
            index,
            &crop.features,
            gps,
            exclude,
            radius_m,
            p,
            &|_, _| true,
            false,
        );
        if id.matched() {
            let [x, y, w, h] = crop.rect;
            for l in &mut id.lines {
                for q in &mut l.line.points {
                    *q = [x + q[0] * w, y + q[1] * h];
                }
            }
            id.crop = Some(crop.rect);
            return id;
        }
        out_of_range = id.out_of_range;
        candidates.extend(id.candidates);
    }
    candidates.sort_by(|a, b| {
        b.inliers
            .cmp(&a.inliers)
            .then(a.reference.cmp(&b.reference))
    });
    Identification {
        gps,
        candidates,
        out_of_range,
        fell_back: false,
        verdict: Verdict::NoMatch,
        lines: vec![],
        crop: None,
    }
}

/// [`identify_with`]; `far`: when nothing nearby verifies, also compare the
/// far references most alike.
#[allow(clippy::too_many_arguments)]
fn identify_inner(
    index: &Index,
    query: &Extracted,
    gps: Option<[f64; 2]>,
    exclude: &[&str],
    radius_m: f64,
    p: &Params,
    use_line: &dyn Fn(&Reference, &Line) -> bool,
    far: bool,
) -> Identification {
    let compare_with = |r: &Reference, f: &Extracted, scale: f64, distance_m: Option<f64>| {
        let g = PairGeometry::new(f, query, p);
        (
            Candidate {
                reference: r.id.clone(),
                distance_m: distance_m.map(f64::round),
                matches: g.pairs.len(),
                inliers: g.global_inliers(),
                inlier_ratio: (g.inlier_ratio() * 1000.0).round() / 1000.0,
                spread: (g.spread() * 1000.0).round() / 1000.0,
                warp: g.warp(),
                same_rock: g.same_rock(p),
                area_uuid: r.sidecar.photo.area_uuid.clone(),
                centre: g.centre().map(|c| c.map(|v| (v * 1000.0).round() / 1000.0)),
                scale,
            },
            g,
        )
    };
    let compare =
        |r: &Reference, distance_m: Option<f64>| compare_with(r, &r.features, 1.0, distance_m);
    let mut out_of_range = Vec::new();
    let mut scored: Vec<(Candidate, &Reference, PairGeometry)> = Vec::new();
    for r in index
        .references
        .iter()
        .filter(|r| !exclude.contains(&r.id.as_str()))
    {
        let distance_m = gps.zip(r.sidecar.photo.gps).map(|(a, b)| metres(a, b));
        if distance_m.is_some_and(|d| d > radius_m) {
            out_of_range.push((r, distance_m));
            continue;
        }
        let (c, g) = compare(r, distance_m);
        scored.push((c, r, g));
    }
    // A phone fix under a cliff can be kilometres off (one field photo was 7 km out).
    // When nothing nearby matches, try the rest before giving up.
    let fell_back = far && !scored.iter().any(|s| s.0.verified(p)) && !out_of_range.is_empty();
    if fell_back {
        for (r, distance_m) in fallback_shortlist(&mut out_of_range, query) {
            let (c, g) = compare(r, distance_m);
            scored.push((c, r, g));
        }
    }
    // Still nothing: maybe the photo was taken from farther back than the
    // references, so the wall shows smaller. Compare each reference's shrunk
    // copies, largest first, and take the first that verifies. One that only
    // comes close is not kept: small copies have few features, so chance
    // agreement there would put walls in "not sure" answers that aren't in
    // the photo.
    if !scored.iter().any(|s| s.0.verified(p)) {
        for (c, r, g) in &mut scored {
            for (f, &scale) in r.scaled.iter().zip(&SCALES) {
                let (sc, sg) = compare_with(r, f, scale, c.distance_m);
                if sc.verified(p) {
                    *c = sc;
                    *g = sg;
                    break;
                }
            }
        }
    }
    let out_of_range = out_of_range.len();
    scored.sort_by(|a, b| {
        b.0.inliers
            .cmp(&a.0.inliers)
            .then(a.0.reference.cmp(&b.0.reference))
    });

    // Best line per climb: higher tier first, then more inliers, then the better-matching reference.
    let mut lines: Vec<IdentifiedLine> = Vec::new();
    let candidates: Vec<Candidate> = scored.iter().map(|s| s.0.clone()).collect();
    let verdict = decide(&candidates, p);
    let sources = scored.iter().filter(|s| s.0.verified(p)).take(
        if matches!(verdict, Verdict::Match { .. }) {
            MAX_SOURCES
        } else {
            0
        },
    );
    for (c, r, g) in sources {
        for l in r
            .sidecar
            .lines
            .iter()
            .filter(|l| l.is_drawn() && use_line(r, l))
        {
            let Some(proj) = project_line(l, g, p) else {
                continue;
            };
            let key = |x: &Projected| (x.tier, std::cmp::Reverse(x.inliers));
            match lines.iter_mut().find(|x| x.line.climb_uuid == l.climb_uuid) {
                Some(have) if key(&proj) < key(&have.line) => {
                    *have = IdentifiedLine {
                        reference: c.reference.clone(),
                        line: proj,
                    }
                }
                Some(_) => {}
                None => lines.push(IdentifiedLine {
                    reference: c.reference.clone(),
                    line: proj,
                }),
            }
        }
    }
    // Left to right by where each line starts, as a topo reads.
    lines.sort_by(|a, b| {
        let x = |l: &IdentifiedLine| l.line.points.first().map_or(0.0, |p| p[0]);
        x(a).total_cmp(&x(b))
    });
    Identification {
        gps,
        candidates,
        out_of_range,
        fell_back,
        verdict,
        lines,
        crop: None,
    }
}

/// Where the photo-wide inliers between `reference` and `query` lie in the
/// query, in its working-image pixels: the points identify's verdict on that
/// reference rests on. Matches the pair again (about as long as one comparison).
pub fn query_inliers(reference: &Reference, query: &Extracted, p: &Params) -> Vec<[f64; 2]> {
    let g = PairGeometry::new(&reference.features, query, p);
    g.global.as_ref().map_or_else(Vec::new, |fit| {
        fit.inliers.iter().map(|&i| g.pairs[i].1).collect()
    })
}

/// Takes the far references to compare out of `far`: all of them when there are at
/// most [`FALLBACK_MAX`], else the [`FALLBACK_MAX`] with the most [`prescreen`] hits
/// (ties by id, so runs repeat). The rest stay in `far`.
fn fallback_shortlist<'a>(
    far: &mut Vec<(&'a Reference, Option<f64>)>,
    query: &Extracted,
) -> Vec<(&'a Reference, Option<f64>)> {
    if far.len() <= FALLBACK_MAX {
        return std::mem::take(far);
    }
    let mut ranked: Vec<(usize, (&Reference, Option<f64>))> = far
        .drain(..)
        .map(|f| (prescreen(&f.0.features, query), f))
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.0.id.cmp(&b.1.0.id)));
    let rest = ranked.split_off(FALLBACK_MAX);
    far.extend(rest.into_iter().map(|r| r.1));
    ranked.into_iter().map(|r| r.1).collect()
}

#[cfg(feature = "native")]
/// Identifies the photo at `path` and writes `identify.json` and `overlay.jpg` to `out`.
pub fn run(
    index: &Index,
    path: &Path,
    exclude: &[&str],
    radius_m: f64,
    out: &Path,
    p: &Params,
) -> Result<Identification> {
    let gps = PhotoFacts::read(path)?.gps;
    let query = Extracted::from_path(path)?;
    let id = identify(index, &query, gps, exclude, radius_m, p);
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    std::fs::write(
        out.join("identify.json"),
        serde_json::to_string_pretty(&id)?,
    )?;
    let lines: Vec<Projected> = id.lines.iter().map(|l| l.line.clone()).collect();
    draw_overlay(&query, None, &lines, &out.join("overlay.jpg"))?;
    Ok(id)
}

/// A short text summary for the terminal.
pub fn summary(id: &Identification) -> String {
    let mut s = String::new();
    match (&id.verdict, id.best()) {
        (_, Some(c)) => {
            let _ = writeln!(s, "Matched {} ({} inliers).", c.reference, c.inliers);
        }
        (Verdict::Unsure { .. }, _) => {
            s += "Not sure. Closest references:\n";
            for c in id.unsure_top() {
                let _ = writeln!(s, "  {} ({} inliers)", c.reference, c.inliers);
            }
        }
        _ => s += "No match: no reference photo shows this rock.\n",
    }
    let _ = writeln!(
        s,
        "{} references compared, {} skipped as more than the radius away{}.",
        id.candidates.len(),
        id.out_of_range,
        match (id.fell_back, id.out_of_range) {
            (true, 0) => " (nothing nearby matched, so all were tried)",
            (true, _) => " (nothing nearby matched, so the far ones most alike were tried)",
            _ => "",
        }
    );
    for l in &id.lines {
        let tier = match l.line.tier {
            Tier::High => "solid",
            Tier::Medium => "dashed",
            Tier::Low => "legend only",
        };
        let _ = writeln!(
            s,
            "  {} ({tier}, {} inliers)",
            l.line.climb_name, l.line.inliers
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::homography::Warp;
    use climbid_engine_topo::format::{Line, Photo};

    fn reference(id: &str, gps: Option<[f64; 2]>, seed: u64) -> Reference {
        let img = crate::features::tests_support::texture(480, 640, seed);
        let mut sidecar: Sidecar = serde_json::from_value(serde_json::json!({
            "schema": "climbid-engine/topo@1",
            "photo": {"id": id, "width": 480, "height": 640},
            "lines": [],
            "updated_at": "2026-12-03T00:00:00Z"
        }))
        .unwrap();
        sidecar.photo = Photo {
            gps,
            ..sidecar.photo
        };
        sidecar.lines.push(
            serde_json::from_value::<Line>(serde_json::json!({
                "climb_uuid": format!("local:{id}-route"),
                "climb_name": format!("{id} route"),
                "points": [[0.4, 0.9], [0.45, 0.5], [0.5, 0.1]]
            }))
            .unwrap(),
        );
        Reference {
            id: id.into(),
            sidecar,
            features: Extracted::from_image(img).unwrap(),
            scaled: vec![],
        }
    }

    fn cand(
        reference: &str,
        area: Option<&str>,
        inliers: usize,
        spread: f64,
        warp: Warp,
    ) -> Candidate {
        Candidate {
            reference: reference.into(),
            distance_m: None,
            matches: inliers * 3,
            inliers,
            inlier_ratio: 0.33,
            spread,
            warp: Some(warp),
            same_rock: inliers >= Params::default().min_global,
            area_uuid: area.map(str::to_string),
            centre: None,
            scale: 1.0,
        }
    }

    const FLAT: Warp = Warp {
        folds: false,
        scale: 1.0,
        scale_range: 1.5,
        anisotropy: 1.2,
    };
    const FOLDED: Warp = Warp {
        folds: true,
        scale: 0.0,
        scale_range: f64::INFINITY,
        anisotropy: f64::INFINITY,
    };

    fn identification(candidates: Vec<Candidate>) -> Identification {
        let verdict = decide(&candidates, &Params::default());
        Identification {
            gps: None,
            candidates,
            out_of_range: 0,
            fell_back: false,
            verdict,
            lines: vec![],
            crop: None,
        }
    }

    #[test]
    fn a_match_that_only_just_verifies_is_a_new_view() {
        let p = Params::default();
        // Inliers over most of the wall: a view the references already cover.
        assert!(!identification(vec![cand("a", Some("A"), 300, 0.4, FLAT)]).new_view(&p));
        // Verified, but on under twice the spread a match needs: a new angle.
        let id = identification(vec![cand("a", Some("A"), 300, 0.2, FLAT)]);
        assert!(id.matched());
        assert!(id.new_view(&p));
        // Right at the line is not new; just under it is.
        let at = NEW_VIEW_SPREAD * p.min_spread;
        assert!(!identification(vec![cand("a", Some("A"), 300, at, FLAT)]).new_view(&p));
        assert!(identification(vec![cand("a", Some("A"), 300, at - 0.01, FLAT)]).new_view(&p));
        // Another reference covers this view well: not new, whichever one is best.
        let both = identification(vec![
            cand("a", Some("A"), 400, 0.2, FLAT),
            cand("b", Some("A"), 100, 0.5, FLAT),
        ]);
        assert!(both.matched());
        assert!(!both.new_view(&p));
        // A reference with a wide spread that doesn't verify (folds) doesn't count.
        let folded = identification(vec![
            cand("a", Some("A"), 300, 0.2, FLAT),
            cand("b", Some("A"), 300, 0.6, FOLDED),
        ]);
        assert!(folded.new_view(&p));
        // Not a match at all, however narrow: nothing to offer.
        let unsure = identification(vec![cand("a", Some("A"), 300, 0.05, FLAT)]);
        assert!(!unsure.matched());
        assert!(!unsure.new_view(&p));
        assert!(!identification(vec![]).new_view(&p));
    }

    #[test]
    fn decides_match_unsure_or_no_match() {
        let p = Params::default();
        // Plenty of well-spread inliers and a sane homography: a match.
        let v = decide(&[cand("a", Some("A"), 300, 0.4, FLAT)], &p);
        assert_eq!(
            v,
            Verdict::Match {
                reference: "a".into()
            }
        );

        // Enough inliers, but bunched on one patch: not sure.
        let v = decide(&[cand("a", Some("A"), 300, 0.05, FLAT)], &p);
        assert_eq!(
            v,
            Verdict::Unsure {
                top: vec!["a".into()]
            }
        );

        // Enough inliers, but the fit folds the photo over: no lines, not even a guess.
        let v = decide(&[cand("a", Some("A"), 300, 0.4, FOLDED)], &p);
        assert_eq!(v, Verdict::NoMatch);

        // Enough inliers, but squashed flat: not sure.
        let squashed = Warp {
            anisotropy: 9.0,
            ..FLAT
        };
        let v = decide(&[cand("a", Some("A"), 300, 0.4, squashed)], &p);
        assert_eq!(
            v,
            Verdict::Unsure {
                top: vec!["a".into()]
            }
        );

        // Chance-level inliers everywhere: no match.
        let v = decide(&[cand("a", Some("A"), 10, 0.06, FLAT)], &p);
        assert_eq!(v, Verdict::NoMatch);
    }

    #[test]
    fn unsure_names_up_to_three_walls_once_each() {
        let p = Params::default();
        let cs = [
            cand("a1", Some("A"), 35, 0.1, FLAT),
            cand("a2", Some("A"), 30, 0.1, FLAT),
            cand("b", Some("B"), 25, 0.1, FLAT),
            cand("x", None, 22, 0.1, FOLDED),
            cand("c", Some("C"), 20, 0.1, FLAT),
            cand("d", Some("D"), 18, 0.1, FLAT),
            cand("e", Some("E"), 9, 0.1, FLAT),
        ];
        let mut many = cand("f", Some("F"), 24, 0.1, FLAT);
        many.matches = 1200;
        many.inlier_ratio = 0.02;
        let cs: Vec<_> = std::iter::once(many).chain(cs).collect();
        let v = decide(&cs, &p);
        assert_eq!(
            v,
            Verdict::Unsure {
                top: vec!["a1".into(), "b".into(), "c".into()]
            }
        );
    }

    #[test]
    fn point_in_polygon() {
        let tri = [[0.1, 0.9], [0.5, 0.1], [0.9, 0.9]];
        assert!(inside([0.5, 0.6], &tri));
        assert!(!inside([0.1, 0.1], &tri));
        assert!(!inside([0.95, 0.95], &tri));
    }

    #[test]
    fn finds_the_matching_reference_and_skips_far_ones() {
        let index = Index {
            references: vec![
                reference("wall", Some([43.4136, -89.7124]), 7),
                reference("other", Some([43.4137, -89.7124]), 99),
                reference("far", Some([43.43, -89.70]), 7),
            ],
        };
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 7)).unwrap();
        let p = Params::default();
        let id = identify(&index, &query, Some([43.4136, -89.7125]), &[], RADIUS_M, &p);
        assert!(id.matched());
        assert_eq!(id.out_of_range, 1);
        assert_eq!(id.candidates[0].reference, "wall");
        assert!(!id.candidates[1].same_rock);
        assert_eq!(id.lines.len(), 1);
        assert_eq!(id.lines[0].line.climb_name, "wall route");
        assert_eq!(id.lines[0].line.tier, Tier::High);
        assert!(!id.fell_back);

        // With "wall" held out nothing nearby matches, so the far reference of the
        // same rock (a bad GPS fix) is tried and found.
        let gps = Some([43.4136, -89.7125]);
        let id = identify(&index, &query, gps, &["wall"], RADIUS_M, &p);
        assert!(id.fell_back);
        assert_eq!(id.out_of_range, 0);
        assert_eq!(id.candidates[0].reference, "far");
        assert!(id.matched());

        // With both held out there is no match at all.
        let id = identify(&index, &query, gps, &["wall", "far"], RADIUS_M, &p);
        assert!(!id.matched());
        assert!(id.lines.is_empty());
    }

    #[test]
    fn a_photo_counts_once_it_has_a_drawn_line_or_pin_or_shows_a_boulder() {
        use climbid_engine_topo::format::Shape;
        let mut s = reference("wall", None, 7).sidecar;
        assert!(Reference::counts(&s));
        s.lines[0].points.truncate(1); // a start only
        assert!(!Reference::counts(&s));
        s.lines[0].shape = Shape::Pin; // one point is a whole pin
        assert!(Reference::counts(&s));
        s.lines.clear();
        assert!(!Reference::counts(&s));
        s.photo.boulder = true;
        assert!(
            Reference::counts(&s),
            "a boulder counts before its problems are marked"
        );
        s.photo.role = Role::Test;
        assert!(!Reference::counts(&s), "held-out photos never count");
    }

    #[test]
    fn a_boulder_with_no_marks_matches_and_its_pins_come_through() {
        use climbid_engine_topo::format::Shape;
        let mut unmarked = reference("boulder", None, 7);
        unmarked.sidecar.lines.clear();
        unmarked.sidecar.photo.boulder = true;
        unmarked.sidecar.photo.area_uuid = Some("the-egg".into());
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 7)).unwrap();
        let p = Params::default();
        let id = identify(
            &Index {
                references: vec![unmarked],
            },
            &query,
            None,
            &[],
            RADIUS_M,
            &p,
        );
        assert!(id.matched());
        assert_eq!(id.best().unwrap().area_uuid.as_deref(), Some("the-egg"));
        assert!(id.lines.is_empty());

        let mut pinned = reference("boulder", None, 7);
        let pin = &mut pinned.sidecar.lines[0];
        pin.shape = Shape::Pin;
        pin.approximate = true;
        pin.points = vec![[0.4, 0.8]];
        let id = identify(
            &Index {
                references: vec![pinned],
            },
            &query,
            None,
            &[],
            RADIUS_M,
            &p,
        );
        assert_eq!(id.lines.len(), 1);
        let l = &id.lines[0].line;
        assert_eq!(
            (l.shape, l.approximate, l.points.len()),
            (Shape::Pin, true, 1)
        );
        assert!((l.points[0][0] - 0.4).abs() < 0.02 && (l.points[0][1] - 0.8).abs() < 0.02);
    }

    #[test]
    fn fallback_compares_only_the_far_references_most_alike() {
        let p = Params::default();
        let here = [43.4136, -89.7125];
        // A nearby reference of other rock, and FALLBACK_MAX + 5 far ones: decoys made
        // from four unrelated textures, and the query's own rock under an id that sorts
        // last, so only the prescreen can pick it.
        let mut references = vec![reference("near", Some([43.4137, -89.7124]), 99)];
        let decoys: Vec<Reference> = (0..4)
            .map(|k| reference("decoy", Some([43.43, -89.70]), 200 + k))
            .collect();
        for k in 0..FALLBACK_MAX + 4 {
            let d = &decoys[k % 4];
            references.push(Reference {
                id: format!("decoy-{k:02}"),
                sidecar: d.sidecar.clone(),
                features: d.features.clone(),
                scaled: vec![],
            });
        }
        references.push(reference("zz-wall", Some([43.44, -89.69]), 7));
        let index = Index { references };
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 7)).unwrap();

        // About 4096 features at 80 bytes each per reference (a quarter of before).
        let per_ref = index.feature_bytes() / index.references.len();
        assert!(
            per_ref <= index.references[0].features.len() * 80 + 64,
            "{per_ref}"
        );

        let id = identify(&index, &query, Some(here), &[], RADIUS_M, &p);
        assert!(id.fell_back);
        assert!(id.matched(), "{}", summary(&id));
        assert_eq!(id.candidates[0].reference, "zz-wall");
        // The nearby one plus FALLBACK_MAX far ones compared; the other 5 skipped.
        assert_eq!(id.candidates.len(), 1 + FALLBACK_MAX);
        assert_eq!(id.out_of_range, 5);
        assert!(
            summary(&id).contains("the far ones most alike were tried"),
            "{}",
            summary(&id)
        );

        // The real rock is among the most alike, so it is never the one dropped.
        let mut far: Vec<(&Reference, Option<f64>)> =
            index.references[1..].iter().map(|r| (r, None)).collect();
        let picked = fallback_shortlist(&mut far, &query);
        assert_eq!(picked.len(), FALLBACK_MAX);
        assert_eq!(far.len(), 5);
        assert_eq!(picked[0].0.id, "zz-wall");
        // Repeatable: the same query picks the same references.
        let mut again: Vec<(&Reference, Option<f64>)> =
            index.references[1..].iter().map(|r| (r, None)).collect();
        let ids =
            |v: &[(&Reference, Option<f64>)]| v.iter().map(|r| r.0.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&fallback_shortlist(&mut again, &query)), ids(&picked));
    }

    #[test]
    fn query_inliers_lie_inside_the_query_and_number_the_candidates_inliers() {
        let r = reference("wall", None, 7);
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 7)).unwrap();
        let p = Params::default();
        let pts = query_inliers(&r, &query, &p);
        let index = Index {
            references: vec![reference("wall", None, 7)],
        };
        let id = identify(&index, &query, None, &[], RADIUS_M, &p);
        assert_eq!(pts.len(), id.candidates[0].inliers);
        assert!(pts.len() >= p.min_global);
        let (w, h) = (f64::from(query.width), f64::from(query.height));
        assert!(
            pts.iter()
                .all(|q| (0.0..=w).contains(&q[0]) && (0.0..=h).contains(&q[1]))
        );
        // Other rock: too few to be the same rock.
        let other = reference("other", None, 99);
        assert!(query_inliers(&other, &query, &p).len() < p.min_global);
    }

    /// A wall photographed from farther back than its reference, over a close
    /// boulder filling the rest of the frame: the reference as taken can't match
    /// it, its shrunk copies can, and the lines land on the wall's part.
    #[test]
    fn a_wall_shot_from_farther_back_behind_a_boulder_matches_a_shrunk_copy() {
        use crate::features::tests_support::{busy, texture};
        use crate::matcher::shrink;
        let (w, h) = (1600, 1200);
        let wall = texture(w, h, 7);
        let mut r = reference("wall", None, 7);
        r.sidecar.photo.width = w;
        r.sidecar.photo.height = h;
        r.features = Extracted::from_image(wall.clone()).unwrap();
        // The photo: the wall at 0.45 of the reference's size, top centre, and
        // the boulder everywhere else (over half the frame).
        let small = shrink(&wall, 0.45).to_rgb8();
        let mut photo = busy(w, h, 99);
        let x0 = (w - small.width()) / 2;
        image::imageops::replace(&mut photo, &small, i64::from(x0), 0);
        let query = Extracted::from_image(image::DynamicImage::ImageRgb8(photo)).unwrap();
        let p = Params::default();

        let as_taken = Index {
            references: vec![Reference {
                id: r.id.clone(),
                sidecar: r.sidecar.clone(),
                features: r.features.clone(),
                scaled: vec![],
            }],
        };
        let id = identify(&as_taken, &query, None, &[], RADIUS_M, &p);
        assert!(!id.matched(), "{}", summary(&id));

        r.scaled = SCALES
            .iter()
            .map(|&s| Extracted::shrunk(&wall, s).unwrap())
            .collect();
        let index = Index {
            references: vec![r],
        };
        let id = identify(&index, &query, None, &[], RADIUS_M, &p);
        assert!(id.matched(), "{}", summary(&id));
        let best = id.best().unwrap();
        assert!(SCALES.contains(&best.scale), "{best:?}");
        assert_eq!(serde_json::to_value(best).unwrap()["scale"], best.scale);
        // The line runs up the wall's part of the photo, not over the boulder.
        assert_eq!(id.lines.len(), 1);
        let (left, right) = (
            f64::from(x0) / f64::from(w),
            1.0 - f64::from(x0) / f64::from(w),
        );
        for q in &id.lines[0].line.points {
            assert!((left..right).contains(&q[0]) && q[1] < 0.47, "{q:?}");
        }
    }

    /// A wall far away, a quarter of its reference's size in the photo as
    /// taken: the photo at working size matches nothing, even with the shrunk
    /// copies, but a full-resolution crop around it does, and its line lands
    /// on the wall in fractions of the whole photo.
    #[test]
    fn a_far_wall_matches_in_a_full_resolution_crop() {
        use crate::features::tests_support::{busy, texture};
        use crate::matcher::shrink;
        let wall = texture(1600, 1200, 7);
        let mut r = reference("wall", None, 7);
        r.sidecar.photo.width = 1600;
        r.sidecar.photo.height = 1200;
        r.features = Extracted::from_image(wall.clone()).unwrap();
        r.scaled = SCALES
            .iter()
            .map(|&s| Extracted::shrunk(&wall, s).unwrap())
            .collect();
        let index = Index {
            references: vec![r],
        };
        // The phone's original, 4000 x 3000: boulder everywhere, the wall
        // 1000 px wide in the top right (a quarter of 1600 at working size).
        let (big_w, big_h) = (4000u32, 3000u32);
        let mut photo = busy(big_w, big_h, 99);
        let small = image::imageops::resize(
            &wall.to_rgb8(),
            1000,
            750,
            image::imageops::FilterType::Triangle,
        );
        image::imageops::replace(&mut photo, &small, 2700, 300);
        let photo = image::DynamicImage::ImageRgb8(photo);
        let p = Params::default();
        let whole = Extracted::from_image(shrink(&photo, 0.4)).unwrap();
        assert!(!identify(&index, &whole, None, &[], RADIUS_M, &p).matched());

        let crops: Vec<Crop> = [[0.0, 0.0], [0.45, 0.0], [0.0, 0.45], [0.45, 0.45]]
            .iter()
            .map(|&[x, y]| {
                let rect = [x, y, 0.55, 0.55];
                let px = |v: f64, side: u32| (v * f64::from(side)).round() as u32;
                let part =
                    photo.crop_imm(px(x, big_w), px(y, big_h), px(0.55, big_w), px(0.55, big_h));
                Crop {
                    features: Extracted::from_image(part).unwrap(),
                    rect,
                }
            })
            .collect();
        let id = identify_crops(&index, &crops, None, &[], RADIUS_M, &p);
        assert!(id.matched(), "{}", summary(&id));
        assert_eq!(id.crop, Some([0.45, 0.0, 0.55, 0.55]));
        // The reference's line runs x 0.4 to 0.5, y 0.9 to 0.1 of the wall,
        // which spans x 0.675..0.925 and y 0.1..0.35 of the photo.
        assert_eq!(id.lines.len(), 1);
        for q in &id.lines[0].line.points {
            assert!(
                (0.74..0.82).contains(&q[0]) && (0.11..0.35).contains(&q[1]),
                "{q:?}"
            );
        }
        // Crops of other rock: no match, and never "not sure".
        let none = identify_crops(&index, &crops[..1], None, &[], RADIUS_M, &p);
        assert_eq!(none.verdict, Verdict::NoMatch);
        assert!(none.lines.is_empty() && none.crop.is_none());
    }

    #[test]
    fn crop_rects_must_lie_inside_the_photo() {
        assert!(Crop::valid_rect([0.45, 0.45, 0.55, 0.55]));
        assert!(Crop::valid_rect([0.0, 0.0, 1.0, 1.0]));
        for bad in [
            [0.5, 0.0, 0.6, 0.5],
            [-0.1, 0.0, 0.5, 0.5],
            [0.0, 0.0, 0.0, 0.5],
            [0.0, f64::NAN, 0.5, 0.5],
            [0.0, 0.0, 0.5, f64::INFINITY],
        ] {
            assert!(!Crop::valid_rect(bad), "{bad:?}");
        }
    }

    /// A photo the references match as taken never pays for the shrunk copies.
    #[test]
    fn a_match_as_taken_compares_no_shrunk_copy() {
        let mut r = reference("wall", None, 7);
        // Copies that would match nothing: if compared and kept, the test fails.
        r.scaled = vec![reference("x", None, 99).features];
        let index = Index {
            references: vec![r],
        };
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 7)).unwrap();
        let id = identify(&index, &query, None, &[], RADIUS_M, &Params::default());
        assert!(id.matched());
        assert!((id.candidates[0].scale - 1.0).abs() < 1e-9);
        assert!(
            serde_json::to_value(&id.candidates[0])
                .unwrap()
                .get("scale")
                .is_none()
        );
    }

    #[test]
    fn fallback_takes_every_far_reference_when_there_are_few() {
        let refs: Vec<Reference> = (0..3)
            .map(|k| reference(&format!("r{k}"), None, 300 + k))
            .collect();
        let query =
            Extracted::from_image(crate::features::tests_support::texture(480, 640, 1)).unwrap();
        let mut far: Vec<(&Reference, Option<f64>)> =
            refs.iter().map(|r| (r, Some(500.0))).collect();
        let picked = fallback_shortlist(&mut far, &query);
        assert!(far.is_empty());
        // Order kept as given.
        assert_eq!(
            picked.iter().map(|r| r.0.id.as_str()).collect::<Vec<_>>(),
            vec!["r0", "r1", "r2"]
        );
    }
}
