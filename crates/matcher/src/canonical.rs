//! Canonical lines: the newest approved line for a climb is the one that counts.
//! When one is approved on a reference photo, it is carried over onto every other
//! reference photo that has a line for the same climb, the same way identify
//! carries lines onto a climber's photo. Where the two photos don't match well
//! enough to place it, the old line can't be trusted to agree, so it is set aside.

use crate::identify::{Index, Reference, identify_with};
use crate::matcher::Extracted;
use crate::transfer::{PairGeometry, Params, Tier, project_line};
use climbid_engine_topo::format::{Line, Pt};

/// A carried line has to land at least this much inside the target photo.
pub const MIN_IN_FRAME: f64 = 0.3;
/// Simplifying tolerance for a carried line, as a fraction of the photo side.
const SIMPLIFY: f64 = 0.004;

/// What becomes of one climb's line on the target photo.
#[derive(Debug, Clone, PartialEq)]
pub enum Carried {
    /// The approved line, drawn on the target.
    Redrawn(Line),
    /// The photos don't match well enough, or the line falls outside the target.
    Unplaced,
}

/// Whether `from` and `to` show the same rock well enough to move lines between
/// them: the same test identify uses before it draws any line.
pub fn same_wall(g: &PairGeometry, p: &Params) -> bool {
    g.same_rock(p)
        && g.inlier_ratio() >= p.min_ratio
        && g.spread() >= p.min_spread
        && g.warp().is_some_and(|w| w.plausible())
}

/// Carries each of `lines` (drawn on the photo `from` shows) onto the photo `to` shows.
pub fn carry(from: &Extracted, to: &Extracted, lines: &[&Line], p: &Params) -> Vec<Carried> {
    let g = PairGeometry::new(from, to, p);
    let ok = same_wall(&g, p);
    lines
        .iter()
        .map(|l| {
            if !ok || l.points.len() < 2 {
                return Carried::Unplaced;
            }
            match project_line(l, &g, p) {
                Some(pr) if pr.tier != Tier::Low && pr.in_frame >= MIN_IN_FRAME => {
                    to_line(l, &pr.points, &pr.hidden).map_or(Carried::Unplaced, Carried::Redrawn)
                }
                _ => Carried::Unplaced,
            }
        })
        .collect()
}

/// A line carried onto a new photo from a matching reference photo, as a guess
/// for someone to check.
#[derive(Debug, Clone, PartialEq)]
pub struct Guess {
    /// The reference photo the line came from.
    pub from: String,
    pub line: Line,
}

/// Lines for a new photo with none yet: identify it against `index` (as a
/// climber's photo would be) and, on a match, carry over each climb's line from
/// the best-matching references. Only lines that land well (not the low tier, at
/// least [`MIN_IN_FRAME`] inside the photo) come back, simplified like any
/// carried line, left to right. `use_line` picks which reference lines may be
/// carried (pre-filling skips lines that are guesses themselves). Empty when
/// nothing matches well enough to draw lines.
pub fn guesses(
    index: &Index,
    query: &Extracted,
    gps: Option<[f64; 2]>,
    exclude: &[&str],
    radius_m: f64,
    p: &Params,
    use_line: &dyn Fn(&Reference, &Line) -> bool,
) -> Vec<Guess> {
    let id = identify_with(index, query, gps, exclude, radius_m, p, use_line);
    if !id.matched() {
        return vec![];
    }
    id.lines
        .iter()
        .filter(|l| l.line.tier != Tier::Low && l.line.in_frame >= MIN_IN_FRAME)
        .filter_map(|l| {
            let r = index.references.iter().find(|r| r.id == l.reference)?;
            let src = r
                .sidecar
                .lines
                .iter()
                .find(|s| s.climb_uuid == l.line.climb_uuid)?;
            let line = to_line(src, &l.line.points, &l.line.hidden)?;
            (line.points.len() >= 2).then(|| Guess {
                from: l.reference.clone(),
                line,
            })
        })
        .collect()
}

/// A sidecar line from a projected one: the part inside the frame, simplified,
/// with the source's hidden stretches kept. Markers don't carry over.
fn to_line(src: &Line, pts: &[Pt], hidden: &[bool]) -> Option<Line> {
    let inside = |q: &Pt| (-0.01..=1.01).contains(&q[0]) && (-0.01..=1.01).contains(&q[1]);
    let first = pts.iter().position(inside)?;
    let last = pts.iter().rposition(inside)?;
    if last <= first {
        return None;
    }
    let pts: Vec<Pt> = pts[first..=last]
        .iter()
        .map(|q| [round(q[0]), round(q[1])])
        .collect();
    let hidden: Vec<bool> = (first..last)
        .map(|i| hidden.get(i).copied().unwrap_or(false))
        .collect();
    let mut fixed = vec![0, pts.len() - 1];
    for i in 1..hidden.len() {
        if hidden[i] != hidden[i - 1] {
            fixed.push(i);
        }
    }
    let keep = simplify(&pts, SIMPLIFY, &fixed);
    let mut ranges: Vec<[usize; 2]> = Vec::new();
    for k in 0..keep.len() - 1 {
        // A kept segment is hidden when the stretch it stands for was.
        let (a, b) = (keep[k], keep[k + 1]);
        let n = (a..b)
            .filter(|&i| hidden.get(i).copied().unwrap_or(false))
            .count();
        if n * 2 > b - a {
            match ranges.last_mut() {
                Some(r) if r[1] == k => r[1] = k + 1,
                _ => ranges.push([k, k + 1]),
            }
        }
    }
    Some(Line {
        climb_uuid: src.climb_uuid.clone(),
        climb_name: src.climb_name.clone(),
        points: keep.iter().map(|&i| pts[i]).collect(),
        hidden: ranges,
        start: src.start,
        end: src.end,
        markers: vec![],
        note: src.note.clone(),
    })
}

fn round(v: f64) -> f64 {
    ((v * 1e5).round() / 1e5).clamp(0.0, 1.0)
}

/// Ramer-Douglas-Peucker between the `fixed` indexes, which are always kept.
fn simplify(pts: &[Pt], eps: f64, fixed: &[usize]) -> Vec<usize> {
    let mut keep: Vec<usize> = fixed.to_vec();
    keep.sort_unstable();
    keep.dedup();
    let mut stack: Vec<(usize, usize)> = keep.windows(2).map(|w| (w[0], w[1])).collect();
    while let Some((a, b)) = stack.pop() {
        let mut best = None;
        let mut best_d = eps;
        for i in a + 1..b {
            let d = dist_to_segment(pts[i], pts[a], pts[b]);
            if d > best_d {
                best = Some(i);
                best_d = d;
            }
        }
        if let Some(i) = best {
            keep.push(i);
            stack.push((a, i));
            stack.push((i, b));
        }
    }
    keep.sort_unstable();
    keep.dedup();
    keep
}

fn dist_to_segment(p: Pt, a: Pt, b: Pt) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx * dx + dy * dy;
    let t = if len > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_topo::format::{EndKind, StartKind};

    fn line(points: Vec<Pt>) -> Line {
        Line {
            climb_uuid: "c1".into(),
            climb_name: "Left Crack".into(),
            points,
            hidden: vec![],
            start: StartKind::Ledge,
            end: EndKind::Anchor,
            markers: vec![],
            note: "the wide one".into(),
        }
    }

    #[test]
    fn a_dense_straight_line_becomes_two_points_and_keeps_its_hidden_stretch() {
        let pts: Vec<Pt> = (0..=10)
            .map(|i| [0.3 + 0.01 * i as f64, 0.9 - 0.08 * i as f64])
            .collect();
        let hidden: Vec<bool> = (0..10).map(|i| i >= 6).collect();
        let l = to_line(&line(vec![]), &pts, &hidden).unwrap();
        assert_eq!(l.points, vec![[0.3, 0.9], [0.36, 0.42], [0.4, 0.1]]);
        assert_eq!(l.hidden, vec![[1, 2]]);
        assert_eq!(
            (l.start, l.end, l.note.as_str()),
            (StartKind::Ledge, EndKind::Anchor, "the wide one")
        );
    }

    #[test]
    fn the_part_outside_the_frame_is_dropped() {
        let pts = vec![[0.5, 1.4], [0.5, 1.2], [0.5, 0.9], [0.5, 0.5], [0.5, 0.1]];
        let l = to_line(&line(vec![]), &pts, &[false; 4]).unwrap();
        assert_eq!(l.points, vec![[0.5, 0.9], [0.5, 0.1]]);
        assert!(to_line(&line(vec![]), &[[2.0, 2.0], [3.0, 3.0]], &[false]).is_none());
    }

    #[test]
    fn a_photo_carries_its_lines_onto_itself_and_not_onto_another_rock() {
        use crate::matcher::Extracted;
        let photo = |seed: u64| {
            let mut out = Vec::new();
            crate::features::tests_support::texture(480, 640, seed)
                .write_to(
                    &mut std::io::Cursor::new(&mut out),
                    image::ImageFormat::Jpeg,
                )
                .unwrap();
            Extracted::from_bytes(&out).unwrap()
        };
        let (a, other) = (photo(7), photo(99));
        let l = line(vec![[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]]);
        let p = Params::default();
        match &carry(&a, &a, &[&l], &p)[0] {
            Carried::Redrawn(got) => {
                assert_eq!(got.climb_uuid, "c1");
                for (g, w) in got.points.iter().zip([[0.3, 0.9], [0.4, 0.1]]) {
                    assert!(
                        (g[0] - w[0]).abs() < 0.02 && (g[1] - w[1]).abs() < 0.02,
                        "{got:?}"
                    );
                }
            }
            c => panic!("{c:?}"),
        }
        assert_eq!(carry(&a, &other, &[&l], &p), vec![Carried::Unplaced]);
    }

    fn photo_reference(id: &str, seed: u64, lines: Vec<Line>) -> Reference {
        let mut sidecar: climbid_engine_topo::format::Sidecar =
            serde_json::from_value(serde_json::json!({
                "schema": "climbid-engine/topo@1",
                "photo": {"id": id, "width": 480, "height": 640},
                "lines": [],
                "updated_at": "2026-12-03T00:00:00Z"
            }))
            .unwrap();
        sidecar.lines = lines;
        Reference {
            id: id.into(),
            sidecar,
            features: Extracted::from_image(crate::features::tests_support::texture(
                480, 640, seed,
            ))
            .unwrap(),
        }
    }

    fn named(uuid: &str, name: &str, points: Vec<Pt>) -> Line {
        Line {
            climb_uuid: uuid.into(),
            climb_name: name.into(),
            ..line(points)
        }
    }

    fn query(seed: u64) -> Extracted {
        Extracted::from_image(crate::features::tests_support::texture(480, 640, seed)).unwrap()
    }

    fn near(g: &[Pt], want: &[Pt]) -> bool {
        g.len() == want.len()
            && g.iter()
                .zip(want)
                .all(|(a, b)| (a[0] - b[0]).abs() < 0.02 && (a[1] - b[1]).abs() < 0.02)
    }

    #[test]
    fn a_new_photo_of_an_annotated_wall_gets_every_matching_references_lines() {
        use climbid_engine_topo::format::{Marker, MarkerKind};
        let mut left = named(
            "c1",
            "Left Crack",
            vec![[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]],
        );
        left.markers = vec![Marker {
            kind: MarkerKind::Belay,
            at: [0.35, 0.5],
        }];
        let index = Index {
            references: vec![
                photo_reference("wall", 7, vec![left]),
                // Another view of the same rock with a climb "wall" doesn't have.
                photo_reference(
                    "twin",
                    7,
                    vec![named(
                        "c2",
                        "Right Face",
                        vec![[0.6, 0.9], [0.62, 0.5], [0.65, 0.2]],
                    )],
                ),
                photo_reference(
                    "other",
                    99,
                    vec![named("c3", "Elsewhere", vec![[0.5, 0.9], [0.5, 0.1]])],
                ),
            ],
        };
        let p = Params::default();
        let got = guesses(&index, &query(7), None, &[], 150.0, &p, &|_, _| true);
        let by: Vec<(&str, &str)> = got
            .iter()
            .map(|g| (g.from.as_str(), g.line.climb_uuid.as_str()))
            .collect();
        // Left to right, each from the photo that has it; nothing from the other rock.
        assert_eq!(by, [("wall", "c1"), ("twin", "c2")]);
        assert!(
            near(&got[0].line.points, &[[0.3, 0.9], [0.4, 0.1]]),
            "{got:?}"
        );
        assert!(
            near(&got[1].line.points, &[[0.6, 0.9], [0.62, 0.5], [0.65, 0.2]])
                || near(&got[1].line.points, &[[0.6, 0.9], [0.65, 0.2]]),
            "{got:?}"
        );
        // The climb's details come along; markers don't (they'd need checking too).
        assert_eq!(got[0].line.climb_name, "Left Crack");
        assert_eq!(got[0].line.note, "the wide one");
        assert!(got[0].line.markers.is_empty());
    }

    #[test]
    fn no_guesses_without_a_match() {
        let index = Index {
            references: vec![photo_reference(
                "other",
                99,
                vec![named("c3", "Elsewhere", vec![[0.5, 0.9], [0.5, 0.1]])],
            )],
        };
        let p = Params::default();
        assert!(guesses(&index, &query(7), None, &[], 150.0, &p, &|_, _| true).is_empty());
        // Nor from an empty index, nor from the photo itself held out.
        let empty = Index { references: vec![] };
        assert!(guesses(&empty, &query(7), None, &[], 150.0, &p, &|_, _| true).is_empty());
        let same = Index {
            references: vec![photo_reference(
                "self",
                7,
                vec![named("c1", "Left Crack", vec![[0.3, 0.9], [0.4, 0.1]])],
            )],
        };
        assert!(guesses(&same, &query(7), None, &["self"], 150.0, &p, &|_, _| true).is_empty());
    }

    #[test]
    fn lines_the_filter_refuses_are_not_carried_but_the_rest_are() {
        let index = Index {
            references: vec![photo_reference(
                "wall",
                7,
                vec![
                    named(
                        "c1",
                        "Left Crack",
                        vec![[0.3, 0.9], [0.35, 0.5], [0.4, 0.1]],
                    ),
                    named("guess", "Someone's guess", vec![[0.6, 0.9], [0.6, 0.2]]),
                    // A climb tagged but not drawn yet has nothing to carry.
                    named("c4", "Tagged only", vec![[0.5, 0.5]]),
                ],
            )],
        };
        let p = Params::default();
        let got = guesses(&index, &query(7), None, &[], 150.0, &p, &|r, l| {
            !(r.id == "wall" && l.climb_uuid == "guess")
        });
        let climbs: Vec<&str> = got.iter().map(|g| g.line.climb_uuid.as_str()).collect();
        assert_eq!(climbs, ["c1"]);
    }
}
