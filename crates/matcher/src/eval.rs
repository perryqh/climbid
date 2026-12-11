//! Hold-one-out test of line transfer: for every pair of annotated photos that
//! share a climb, project the climb's line from one onto the other and compare
//! it with the line drawn there by hand.
//!
//! With `gold`, only the honest test: lines from reference photos projected
//! onto held-out test photos, scored against the test photo's lines a person
//! drew (docs/gold-set.md). Carried or guessed lines on a test photo don't count.

use crate::matcher::Extracted;
use crate::transfer::{PairGeometry, Params, Projected, Tier, line_error, project_line, to_px};
use anyhow::{Context, Result};
use climbid_engine_topo::folder::Folder;
use climbid_engine_topo::format::{Role, Sidecar};
use climbid_engine_topo::store::{Origin, Store};
use image::{Rgb, RgbImage};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct LineResult {
    pub from: String,
    pub to: String,
    pub climb_uuid: String,
    pub climb_name: String,
    /// None when no line could be projected.
    pub tier: Option<Tier>,
    pub method: Option<crate::transfer::Method>,
    pub inliers: usize,
    pub in_frame: f64,
    pub supported: f64,
    /// Mean distance to the hand-drawn line, percent of the image diagonal.
    pub error_pct: Option<f64>,
    /// The projected line is closer to another climb's hand-drawn line than to its own.
    pub wrong_climb: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairResult {
    pub from: String,
    pub to: String,
    pub matches: usize,
    pub global_inliers: usize,
    pub same_rock: bool,
    pub shared_climbs: usize,
    pub overlay: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// Only references onto test photos, scored on lines a person drew.
    pub gold: bool,
    pub photos: usize,
    pub pairs: Vec<PairResult>,
    pub lines: Vec<LineResult>,
}

/// Whether the pair `from` onto `to` is scored. Without `gold`, every pair.
pub fn scored_pair(from: &Sidecar, to: &Sidecar, gold: bool) -> bool {
    !gold || (from.photo.role == Role::Reference && to.photo.role == Role::Test)
}

/// A test photo's sidecar with only the lines a person drew, by their origins.
pub fn gold_lines(sidecar: &Sidecar, origins: &[Origin]) -> Sidecar {
    let mut s = sidecar.clone();
    s.lines.retain(|l| {
        origins
            .iter()
            .find(|o| o.climb_uuid == l.climb_uuid)
            .is_none_or(Origin::by_a_person)
    });
    s
}

pub fn run(
    photos: &Path,
    annotations: &Path,
    out: &Path,
    params: &Params,
    gold: bool,
) -> Result<Report> {
    let folder = Folder::open(photos)?;
    std::fs::create_dir_all(out.join("overlays"))
        .with_context(|| format!("creating {}", out.display()))?;

    let store = Store::open_any(annotations)?;
    let mut sidecars: BTreeMap<String, Sidecar> = BTreeMap::new();
    for id in folder.photos.keys() {
        if let Some(s) = store.sidecar(id)? {
            let s = if gold && s.photo.role == Role::Test {
                gold_lines(&s, &store.origins_of_photo(id)?)
            } else {
                s
            };
            if s.lines.iter().any(|l| l.points.len() >= 2) {
                sidecars.insert(id.clone(), s);
            }
        }
    }
    eprintln!("{} annotated photos; extracting features", sidecars.len());
    let mut feats: BTreeMap<String, Extracted> = BTreeMap::new();
    for id in sidecars.keys() {
        let f = Extracted::from_path(&folder.photos[id].path)?;
        eprintln!("  {id}: {} features", f.len());
        feats.insert(id.clone(), f);
    }

    let mut pairs = Vec::new();
    let mut lines = Vec::new();
    for (a_id, a) in &sidecars {
        for (b_id, b) in &sidecars {
            if a_id == b_id || !scored_pair(a, b, gold) {
                continue;
            }
            let shared: Vec<_> = a
                .lines
                .iter()
                .filter(|la| {
                    la.points.len() >= 2 && b.lines.iter().any(|lb| lb.climb_uuid == la.climb_uuid)
                })
                .collect();
            if shared.is_empty() {
                continue;
            }
            let g = PairGeometry::new(&feats[a_id], &feats[b_id], params);
            let same_rock = g.same_rock(params);
            let mut projected: Vec<Projected> = Vec::new();
            for la in &shared {
                let truth = b
                    .lines
                    .iter()
                    .find(|lb| lb.climb_uuid == la.climb_uuid)
                    .unwrap();
                let proj = if same_rock {
                    project_line(la, &g, params)
                } else {
                    None
                };
                let error_pct = proj
                    .as_ref()
                    .and_then(|p| line_error(&p.points, &truth.points, g.b_size))
                    .map(|e| e * 100.0);
                let wrong_climb = match (&proj, error_pct) {
                    (Some(p), Some(own)) => b
                        .lines
                        .iter()
                        .filter(|o| o.climb_uuid != la.climb_uuid)
                        .any(|o| {
                            line_error(&p.points, &o.points, g.b_size)
                                .is_some_and(|e| e * 100.0 < own)
                        }),
                    _ => false,
                };
                lines.push(LineResult {
                    from: a_id.clone(),
                    to: b_id.clone(),
                    climb_uuid: la.climb_uuid.clone(),
                    climb_name: la.climb_name.clone(),
                    tier: proj.as_ref().map(|p| p.tier),
                    method: proj.as_ref().map(|p| p.method),
                    inliers: proj.as_ref().map_or(0, |p| p.inliers),
                    in_frame: proj.as_ref().map_or(0.0, |p| p.in_frame),
                    supported: proj.as_ref().map_or(0.0, |p| p.supported),
                    error_pct,
                    wrong_climb,
                });
                projected.extend(proj);
            }
            let overlay = if same_rock {
                let name = format!("{}__to__{}.jpg", short(a_id), short(b_id));
                draw_overlay(
                    &feats[b_id],
                    Some(b),
                    &projected,
                    &out.join("overlays").join(&name),
                )?;
                Some(format!("overlays/{name}"))
            } else {
                None
            };
            pairs.push(PairResult {
                from: a_id.clone(),
                to: b_id.clone(),
                matches: g.pairs.len(),
                global_inliers: g.global_inliers(),
                same_rock,
                shared_climbs: shared.len(),
                overlay,
            });
        }
    }
    let report = Report {
        gold,
        photos: sidecars.len(),
        pairs,
        lines,
    };
    std::fs::write(
        out.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(out.join("report.md"), markdown(&report))?;
    Ok(report)
}

fn short(id: &str) -> String {
    // "<uuid>_<millis>" -> first 8 of the uuid and the millis.
    match id.split_once('_') {
        Some((u, t)) => format!("{}_{t}", &u[..u.len().min(8)]),
        None => id.to_string(),
    }
}

fn median(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[v.len() / 2])
}

fn p90(v: &mut [f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[((v.len() as f64 * 0.9).ceil() as usize).saturating_sub(1)])
}

pub fn markdown(r: &Report) -> String {
    let mut s = String::from(if r.gold {
        "# Line transfer: gold test set (references onto held-out test photos)\n\n"
    } else {
        "# Line transfer: hold-one-out results\n\n"
    });
    let same = r.pairs.iter().filter(|p| p.same_rock).count();
    let _ = write!(
        s,
        "{} annotated photos, {} ordered pairs sharing a climb, {} matched as the same rock.\n\n",
        r.photos,
        r.pairs.len(),
        same
    );
    s += "| Tier | Lines | Median error (% of diagonal) | 90th percentile | Under 2% | Wrong climb |\n";
    s += "| --- | --- | --- | --- | --- | --- |\n";
    for (label, tier) in [
        ("High (solid)", Some(Tier::High)),
        ("Medium (dashed)", Some(Tier::Medium)),
        ("Low (legend only)", Some(Tier::Low)),
        ("Not projected", None),
    ] {
        let rows: Vec<&LineResult> = r.lines.iter().filter(|l| l.tier == tier).collect();
        let mut errs: Vec<f64> = rows.iter().filter_map(|l| l.error_pct).collect();
        let under = errs.iter().filter(|e| **e < 2.0).count();
        let wrong = rows.iter().filter(|l| l.wrong_climb).count();
        let f = |v: Option<f64>| v.map_or("-".into(), |x| format!("{x:.2}"));
        let _ = writeln!(
            s,
            "| {label} | {} | {} | {} | {} | {} |",
            rows.len(),
            f(median(&mut errs.clone())),
            f(p90(&mut errs)),
            if rows.is_empty() || tier.is_none() {
                "-".into()
            } else {
                format!("{under}")
            },
            wrong
        );
    }
    s += "\n## Pairs\n\n| From | To | Matches | Inliers | Same rock | Shared climbs | Overlay |\n| --- | --- | --- | --- | --- | --- | --- |\n";
    for p in &r.pairs {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} |",
            short(&p.from),
            short(&p.to),
            p.matches,
            p.global_inliers,
            if p.same_rock { "yes" } else { "no" },
            p.shared_climbs,
            p.overlay.as_deref().unwrap_or("-")
        );
    }
    s += "\n## Lines\n\n| From | To | Climb | Tier | Method | Inliers | Error % | Wrong climb |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n";
    for l in &r.lines {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            short(&l.from),
            short(&l.to),
            l.climb_name,
            l.tier
                .map_or("none".into(), |t| format!("{t:?}").to_lowercase()),
            l.method
                .map_or("-".into(), |m| format!("{m:?}").to_lowercase()),
            l.inliers,
            l.error_pct.map_or("-".into(), |e| format!("{e:.2}")),
            if l.wrong_climb { "yes" } else { "" }
        );
    }
    s
}

/// The target photo with its hand-drawn lines (white) and the projected lines
/// (green high, yellow medium, red low; dashed where unsupported or hidden).
pub(crate) fn draw_overlay(
    target: &Extracted,
    truth: Option<&Sidecar>,
    projected: &[Projected],
    path: &Path,
) -> Result<()> {
    let mut img = render_overlay(target, &[], &[])?;
    let size = (f64::from(img.width()), f64::from(img.height()));
    for l in truth.iter().flat_map(|t| &t.lines) {
        let pts: Vec<[f64; 2]> = l.points.iter().map(|&q| to_px(q, size)).collect();
        for w in pts.windows(2) {
            thick_segment(&mut img, w[0], w[1], 7.0, Rgb([0, 0, 0]), None);
            thick_segment(&mut img, w[0], w[1], 4.0, Rgb([255, 255, 255]), None);
        }
    }
    // Projected lines go over the truth.
    for p in projected {
        draw_projected(&mut img, p, size);
    }
    img.save(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// The target photo (at working size) with `inliers` (working-image pixels) as
/// small cyan dots and the `projected` lines drawn over them: green solid, yellow
/// dashed, red legend only.
pub fn render_overlay(
    target: &Extracted,
    inliers: &[[f64; 2]],
    projected: &[Projected],
) -> Result<RgbImage> {
    let mut img: RgbImage = target
        .image
        .as_ref()
        .context("overlay needs the target image")?
        .to_rgb8();
    let size = (f64::from(img.width()), f64::from(img.height()));
    for q in inliers {
        imageproc::drawing::draw_filled_circle_mut(
            &mut img,
            (q[0].round() as i32, q[1].round() as i32),
            3,
            Rgb([0, 220, 255]),
        );
    }
    for p in projected {
        draw_projected(&mut img, p, size);
    }
    Ok(img)
}

fn draw_projected(img: &mut RgbImage, p: &Projected, size: (f64, f64)) {
    let color = match p.tier {
        Tier::High => Rgb([40, 220, 90]),
        Tier::Medium => Rgb([255, 200, 0]),
        Tier::Low => Rgb([255, 60, 60]),
    };
    let pts: Vec<[f64; 2]> = p.points.iter().map(|&q| to_px(q, size)).collect();
    for (i, w) in pts.windows(2).enumerate() {
        let dash = p.dashed.get(i).copied().unwrap_or(false).then_some(10.0);
        thick_segment(img, w[0], w[1], 3.0, color, dash);
    }
}

fn thick_segment(
    img: &mut RgbImage,
    a: [f64; 2],
    b: [f64; 2],
    width: f64,
    color: Rgb<u8>,
    dash: Option<f64>,
) {
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    let steps = (len / 1.0).ceil().max(1.0) as usize;
    let r = (width / 2.0).round() as i32;
    for k in 0..=steps {
        let t = k as f64 / steps as f64;
        if let Some(d) = dash
            && ((t * len) / d) as i64 % 2 == 1
        {
            continue;
        }
        let (x, y) = (a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]));
        if x < -10.0
            || y < -10.0
            || x > f64::from(img.width()) + 10.0
            || y > f64::from(img.height()) + 10.0
        {
            continue;
        }
        imageproc::drawing::draw_filled_circle_mut(
            img,
            (x.round() as i32, y.round() as i32),
            r,
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_marks_inliers_and_draws_each_tier_in_its_colour() {
        use crate::transfer::Method;
        let img =
            image::DynamicImage::ImageRgb8(RgbImage::from_pixel(200, 100, Rgb([128, 128, 128])));
        let mut target = Extracted::from_features(200, 100, &[]);
        target.image = Some(img);
        let line = |tier, x: f64| Projected {
            climb_uuid: "c".into(),
            climb_name: "c".into(),
            points: vec![[x, 0.1], [x, 0.9]],
            dashed: vec![false],
            hidden: vec![false, false],
            tier,
            method: Method::Global,
            corridor_matches: 0,
            inliers: 0,
            in_frame: 1.0,
            supported: 1.0,
        };
        let out = render_overlay(
            &target,
            &[[10.0, 10.0]],
            &[line(Tier::High, 0.5), line(Tier::Low, 0.8)],
        )
        .unwrap();
        assert_eq!(out.dimensions(), (200, 100));
        assert_eq!(*out.get_pixel(10, 10), Rgb([0, 220, 255]), "inlier dot");
        assert_eq!(*out.get_pixel(100, 50), Rgb([40, 220, 90]), "solid line");
        assert_eq!(
            *out.get_pixel(160, 50),
            Rgb([255, 60, 60]),
            "legend-only line"
        );
        assert_eq!(*out.get_pixel(40, 80), Rgb([128, 128, 128]), "untouched");
        // Features alone (from the cache) can't be drawn on.
        assert!(render_overlay(&Extracted::from_features(200, 100, &[]), &[], &[]).is_err());
    }

    fn sidecar(role: Role, climbs: &[&str]) -> Sidecar {
        let lines: Vec<serde_json::Value> = climbs
            .iter()
            .map(|c| serde_json::json!({"climb_uuid": c, "climb_name": c, "points": [[0.1, 0.9], [0.2, 0.1]]}))
            .collect();
        serde_json::from_value(serde_json::json!({
            "schema": "climbid-engine/topo@1",
            "photo": {"id": "p", "width": 40, "height": 30,
                      "role": if role == Role::Test { "test" } else { "reference" }},
            "lines": lines,
            "updated_at": "2026-12-08T20:00:00Z"
        }))
        .unwrap()
    }

    fn origin(climb: &str, kind: &str, method: Option<&str>) -> Origin {
        Origin {
            photo_id: "p".into(),
            climb_uuid: climb.into(),
            kind: kind.into(),
            from_photo: None,
            by: None,
            approved_by: None,
            at: "2026-12-08T20:00:00Z".into(),
            seq: 0,
            method: method.map(String::from),
        }
    }

    #[test]
    fn gold_scores_references_onto_test_photos_only() {
        let r = sidecar(Role::Reference, &["a"]);
        let t = sidecar(Role::Test, &["a"]);
        assert!(scored_pair(&r, &t, true));
        assert!(!scored_pair(&t, &r, true), "a test photo is never a source");
        assert!(!scored_pair(&r, &r, true));
        assert!(!scored_pair(&t, &t, true));
        // Without gold, everything (the old hold-one-out test).
        for (a, b) in [(&r, &t), (&t, &r), (&r, &r), (&t, &t)] {
            assert!(scored_pair(a, b, false));
        }
    }

    #[test]
    fn gold_lines_keep_only_what_a_person_drew() {
        let t = sidecar(
            Role::Test,
            &["hand", "snapped", "old", "carried", "guess", "aligned"],
        );
        let origins = [
            origin("hand", "drawn", Some("hand")),
            origin("snapped", "drawn", Some("snapped")),
            // "old" has no origin: drawn before origins were kept.
            origin("carried", "redrawn", Some("carried")),
            origin("guess", "identify", Some("guess")),
            origin("aligned", "drawn", Some("manual_aligned")),
        ];
        let kept: Vec<String> = gold_lines(&t, &origins)
            .lines
            .into_iter()
            .map(|l| l.climb_uuid)
            .collect();
        assert_eq!(kept, ["hand", "snapped", "old"]);
        assert_eq!(gold_lines(&t, &[]).lines.len(), 6);
    }
}
