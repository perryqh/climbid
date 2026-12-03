//! Identify a wall from one photo: match it against the annotated reference photos
//! taken nearby, and draw their route lines onto it.

use crate::eval::draw_overlay;
use crate::matcher::Extracted;
use crate::transfer::{PairGeometry, Params, Projected, Tier, project_line};
use anyhow::{Context, Result};
use crag_sight_topo::folder::{Folder, sidecar_path};
use crag_sight_topo::format::{Role, Sidecar};
use crag_sight_topo::pack::metres;
use crag_sight_topo::photo::PhotoFacts;
use serde::Serialize;
use std::path::Path;

/// Reference photos farther than this from the query's GPS are skipped. Phone GPS
/// under a cliff is often off by 50 m or more, so this is generous.
pub const RADIUS_M: f64 = 150.0;
/// Lines come from at most this many matching references.
pub const MAX_SOURCES: usize = 3;

pub struct Reference {
    pub id: String,
    pub sidecar: Sidecar,
    pub features: Extracted,
}

/// Every reference photo with at least one drawn line, with its features.
pub struct Index {
    pub references: Vec<Reference>,
}

impl Index {
    /// Loads references from a photo folder and its sidecars. Features are read from
    /// (or written to) `cache`, keyed by each photo's hash.
    pub fn build(photos: &Path, annotations: &Path, cache: &Path) -> Result<Self> {
        let folder = Folder::open(photos)?;
        let mut references = Vec::new();
        for (id, entry) in &folder.photos {
            let path = sidecar_path(annotations, id);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let sidecar =
                Sidecar::from_json(&text).with_context(|| format!("parsing {}", path.display()))?;
            if sidecar.photo.role != Role::Reference
                || !sidecar.lines.iter().any(|l| l.points.len() >= 2)
            {
                continue;
            }
            let sha = match &sidecar.photo.sha256 {
                Some(s) => s.clone(),
                None => PhotoFacts::read(&entry.path)?.sha256,
            };
            let mut features = Extracted::cached(&entry.path, &sha, cache)?;
            // Matches on trees, sky or the talus say nothing about the wall.
            if let Some(mask) = sidecar.rock_mask.as_ref().filter(|m| m.len() >= 3) {
                features.retain(|p| inside(p, mask));
            }
            references.push(Reference {
                id: id.clone(),
                sidecar,
                features,
            });
        }
        Ok(Self { references })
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
    pub same_rock: bool,
    /// OpenBeta area the reference photo was tagged with, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_uuid: Option<String>,
}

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
    /// References skipped as too far away.
    pub out_of_range: usize,
    /// Nothing near the GPS fix matched, so every reference was compared.
    pub fell_back: bool,
    /// One line per climb, from the best-matching reference that shows it.
    pub lines: Vec<IdentifiedLine>,
}

impl Identification {
    pub fn matched(&self) -> bool {
        self.best().is_some()
    }

    /// The best-matching reference that shows the same rock.
    pub fn best(&self) -> Option<&Candidate> {
        self.candidates.iter().find(|c| c.same_rock)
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
    let compare = |r: &'_ Reference, distance_m: Option<f64>| {
        let g = PairGeometry::new(&r.features, query, p);
        (
            Candidate {
                reference: r.id.clone(),
                distance_m: distance_m.map(|d| d.round()),
                matches: g.pairs.len(),
                inliers: g.global_inliers(),
                same_rock: g.same_rock(p),
                area_uuid: r.sidecar.photo.area_uuid.clone(),
            },
            g,
        )
    };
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
    let fell_back = !scored.iter().any(|s| s.0.same_rock) && !out_of_range.is_empty();
    if fell_back {
        for (r, distance_m) in out_of_range.drain(..) {
            let (c, g) = compare(r, distance_m);
            scored.push((c, r, g));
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
    for (c, r, g) in scored.iter().filter(|s| s.0.same_rock).take(MAX_SOURCES) {
        for l in r.sidecar.lines.iter().filter(|l| l.points.len() >= 2) {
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
        candidates: scored.into_iter().map(|s| s.0).collect(),
        out_of_range,
        fell_back,
        lines,
    }
}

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
    let query = Extracted::from_path(path, crate::matcher::Kind::Xfeat)?;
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
    match id.candidates.iter().find(|c| c.same_rock) {
        Some(c) => s += &format!("Matched {} ({} inliers).\n", c.reference, c.inliers),
        None => s += "No match: no reference photo shows this rock.\n",
    }
    s += &format!(
        "{} references compared, {} skipped as more than the radius away{}.\n",
        id.candidates.len(),
        id.out_of_range,
        if id.fell_back {
            " (nothing nearby matched, so all were tried)"
        } else {
            ""
        }
    );
    for l in &id.lines {
        let tier = match l.line.tier {
            Tier::High => "solid",
            Tier::Medium => "dashed",
            Tier::Low => "legend only",
        };
        s += &format!(
            "  {} ({tier}, {} inliers)\n",
            l.line.climb_name, l.line.inliers
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crag_sight_topo::format::{Line, Photo};

    fn reference(id: &str, gps: Option<[f64; 2]>, seed: u64) -> Reference {
        let img = crate::features::tests_support::texture(480, 640, seed);
        let mut sidecar: Sidecar = serde_json::from_value(serde_json::json!({
            "schema": "crag-sight/topo@1",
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
            features: Extracted::from_image(img, crate::matcher::Kind::Xfeat).unwrap(),
        }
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
        let query = Extracted::from_image(
            crate::features::tests_support::texture(480, 640, 7),
            crate::matcher::Kind::Xfeat,
        )
        .unwrap();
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
}
