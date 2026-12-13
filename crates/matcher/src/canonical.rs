//! Canonical lines: the newest approved line for a climb is the one that counts.
//! When one is approved on a reference photo, it is carried over onto every other
//! reference photo that has a line for the same climb, the same way identify
//! carries lines onto a climber's photo. Where the two photos don't match well
//! enough to place it, the old line can't be trusted to agree, so it is set aside.

use crate::identify::{Index, Reference, identify_with};
use crate::matcher::Extracted;
use crate::transfer::{PairGeometry, Params, Tier, project_line};
use climbid_engine_topo::format::{Line, Pt, Shape};

pub use climbid_engine_lines::carry::MIN_IN_FRAME;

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
            if !ok || !l.is_drawn() {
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
            line.is_drawn().then(|| Guess {
                from: l.reference.clone(),
                line,
            })
        })
        .collect()
}

pub use climbid_engine_lines::carry::{MAX_PICK_ERROR, MAX_PICKS, MIN_PICKS, PickRefusal};

/// Carries `lines` from a photo of `from_size` (pixels, upright) onto one of
/// `to_size`, by the view change that `picks` (matching spots, as fractions of
/// each photo: (on from, on to)) give: `climbid_engine_lines::carry::by_picks`,
/// the code the desk previews with in the browser. For when the matcher can't
/// pair two photos of one wall (a steep shot up the cliff, a big change of
/// angle). Each line comes back like [`carry`]'s, unplaced when less than
/// [`MIN_IN_FRAME`] of it lands on the target.
pub fn carry_by_picks(
    lines: &[&Line],
    from_size: (f64, f64),
    to_size: (f64, f64),
    picks: &[(Pt, Pt)],
) -> Result<Vec<Carried>, PickRefusal> {
    let sources: Vec<climbid_engine_lines::carry::Source> = lines
        .iter()
        .map(|l| climbid_engine_lines::carry::Source {
            points: &l.points,
            hidden: &l.hidden,
        })
        .collect();
    let out = climbid_engine_lines::carry::by_picks(
        &sources,
        from_size,
        to_size,
        picks,
        Params::default().step,
    )?;
    Ok(lines
        .iter()
        .zip(out)
        .map(|(l, e)| match e {
            // A route line's start alone isn't drawn yet, so it isn't carried.
            Some(e) if l.is_drawn() => Carried::Redrawn(from_editable(l, e)),
            _ => Carried::Unplaced,
        })
        .collect())
}

/// A sidecar line from a projected one: the part inside the frame, simplified,
/// with the source's hidden stretches kept (`climbid_engine_lines::editable`,
/// the same conversion the browser makes). Markers don't carry over.
fn to_line(src: &Line, pts: &[Pt], hidden: &[bool]) -> Option<Line> {
    if src.is_pin() {
        return to_pin(src, pts);
    }
    Some(from_editable(
        src,
        climbid_engine_lines::editable(pts, hidden)?,
    ))
}

/// A boulder problem's pin from its projected points: the start (the first),
/// which must land on the photo, and the top-out (the last) when the source has
/// one and it lands there too.
// Exact on purpose: the checks refuse only a point repeating the one before.
#[allow(clippy::float_cmp)]
fn to_pin(src: &Line, pts: &[Pt]) -> Option<Line> {
    let on_photo = |q: &&Pt| q.iter().all(|v| (0.0..=1.0).contains(v));
    let round = |q: &Pt| q.map(|v| (v * 1e5).round() / 1e5);
    let start = pts.first().filter(on_photo)?;
    let mut points = vec![round(start)];
    if src.points.len() == Shape::PIN_POINTS
        && let Some(top) = pts.last().filter(on_photo)
        && round(top) != points[0]
    {
        points.push(round(top));
    }
    Some(Line {
        points,
        hidden: vec![],
        markers: vec![],
        ..src.clone()
    })
}

/// `src` with an editable line's points and hidden ranges. Markers don't carry over.
fn from_editable(src: &Line, e: climbid_engine_lines::Editable) -> Line {
    Line {
        climb_uuid: src.climb_uuid.clone(),
        climb_name: src.climb_name.clone(),
        points: e.points,
        hidden: e.hidden,
        start: src.start,
        end: src.end,
        markers: vec![],
        note: src.note.clone(),
        shape: src.shape,
        approximate: src.approximate,
    }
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
            shape: Shape::Line,
            approximate: false,
        }
    }

    fn pin(points: Vec<Pt>) -> Line {
        Line {
            shape: Shape::Pin,
            approximate: true,
            start: StartKind::Sit,
            ..line(points)
        }
    }

    #[test]
    fn a_pin_keeps_its_start_and_its_top_out_where_they_land_on_the_photo() {
        let pts = vec![[0.3, 0.9], [0.31, 0.7], [0.32, 0.5]];
        let l = to_line(&pin(vec![[0.0, 0.0], [0.0, 0.1]]), &pts, &[false; 2]).unwrap();
        assert_eq!(l.points, vec![[0.3, 0.9], [0.32, 0.5]]);
        assert!(l.is_pin() && l.approximate && l.hidden.is_empty());
        assert_eq!(l.start, StartKind::Sit);
        // No top-out on the source: the start alone.
        let l = to_line(&pin(vec![[0.0, 0.0]]), &pts[..1], &[]).unwrap();
        assert_eq!(l.points, vec![[0.3, 0.9]]);
        // The top-out lands off the photo: the start alone.
        let off = vec![[0.3, 0.9], [0.3, 0.2], [0.3, -0.3]];
        let l = to_line(&pin(vec![[0.0, 0.0], [0.0, 0.1]]), &off, &[false; 2]).unwrap();
        assert_eq!(l.points, vec![[0.3, 0.9]]);
        // The start lands off the photo: nothing to place.
        assert!(to_line(&pin(vec![[0.0, 0.0]]), &[[1.3, 0.9]], &[]).is_none());
    }

    #[test]
    fn a_photo_carries_a_pin_onto_itself_but_not_a_start_only_line() {
        use crate::matcher::Extracted;
        let mut out = Vec::new();
        crate::features::tests_support::texture(480, 640, 7)
            .write_to(
                &mut std::io::Cursor::new(&mut out),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let a = Extracted::from_bytes(&out).unwrap();
        let p = Params::default();
        let start_only = line(vec![[0.6, 0.8]]);
        let one = pin(vec![[0.4, 0.8]]);
        let got = carry(&a, &a, &[&one, &start_only], &p);
        match &got[0] {
            Carried::Redrawn(l) => {
                assert!(l.is_pin() && l.approximate, "{l:?}");
                assert_eq!(l.points.len(), 1);
                assert!((l.points[0][0] - 0.4).abs() < 0.02 && (l.points[0][1] - 0.8).abs() < 0.02);
            }
            c @ Carried::Unplaced => panic!("{c:?}"),
        }
        assert_eq!(got[1], Carried::Unplaced);
    }

    #[test]
    fn a_dense_straight_line_becomes_two_points_and_keeps_its_hidden_stretch() {
        let pts: Vec<Pt> = (0..=10)
            .map(|i| [0.3 + 0.01 * f64::from(i), 0.9 - 0.08 * f64::from(i)])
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
            c @ Carried::Unplaced => panic!("{c:?}"),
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
            scaled: vec![],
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
        let left = &got[0].line.markers;
        assert!(left.is_empty(), "{left:?}");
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
        let left = guesses(&index, &query(7), None, &[], 150.0, &p, &|_, _| true);
        assert!(left.is_empty(), "{left:?}");
        // Nor from an empty index, nor from the photo itself held out.
        let empty = Index { references: vec![] };
        let left = guesses(&empty, &query(7), None, &[], 150.0, &p, &|_, _| true);
        assert!(left.is_empty(), "{left:?}");
        let same = Index {
            references: vec![photo_reference(
                "self",
                7,
                vec![named("c1", "Left Crack", vec![[0.3, 0.9], [0.4, 0.1]])],
            )],
        };
        let left = guesses(&same, &query(7), None, &["self"], 150.0, &p, &|_, _| true);
        assert!(left.is_empty(), "{left:?}");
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

    /// Spots on "from" and where a known view change (half size, moved right
    /// and down) puts them on "to".
    fn picks(spots: &[Pt]) -> Vec<(Pt, Pt)> {
        spots
            .iter()
            .map(|&q| (q, [0.25 + 0.5 * q[0], 0.2 + 0.5 * q[1]]))
            .collect()
    }

    const CORNERS: [Pt; 4] = [[0.1, 0.1], [0.9, 0.15], [0.85, 0.9], [0.15, 0.85]];
    const SIZE: (f64, f64) = (480.0, 640.0);

    #[test]
    fn spots_picked_by_hand_carry_lines_through_their_view_change() {
        let mut l = line(vec![[0.2, 0.8], [0.25, 0.5], [0.3, 0.2]]);
        l.hidden = vec![[1, 2]];
        let out = carry_by_picks(&[&l], SIZE, SIZE, &picks(&CORNERS)).unwrap();
        let Carried::Redrawn(got) = &out[0] else {
            panic!("{out:?}")
        };
        let want: Vec<Pt> = l
            .points
            .iter()
            .map(|q| [0.25 + 0.5 * q[0], 0.2 + 0.5 * q[1]])
            .collect();
        assert!(near(&got.points, &want), "{got:?}");
        assert_eq!(got.hidden, vec![[1, 2]], "the hidden stretch comes along");
        assert_eq!(
            (got.climb_uuid.as_str(), got.note.as_str()),
            ("c1", "the wide one")
        );

        // More spots that agree are fine, and so is a different photo size.
        let mut five = CORNERS.to_vec();
        five.push([0.5, 0.45]);
        let wide = (640.0, 480.0);
        let out = carry_by_picks(&[&l], SIZE, wide, &picks(&five)).unwrap();
        let Carried::Redrawn(got) = &out[0] else {
            panic!("{out:?}")
        };
        assert!(near(&got.points, &want), "{got:?}");
    }

    #[test]
    fn a_line_that_lands_off_the_photo_is_unplaced() {
        // Twice the size, about the middle: the photo's edges map off the target.
        let inner: Vec<(Pt, Pt)> = [[0.3, 0.3], [0.7, 0.32], [0.68, 0.7], [0.32, 0.68]]
            .iter()
            .map(|&q: &Pt| (q, [q[0] * 2.0 - 0.5, q[1] * 2.0 - 0.5]))
            .collect();
        let off = line(vec![[0.05, 0.95], [0.08, 0.6], [0.1, 0.05]]);
        let on = line(vec![[0.45, 0.6], [0.5, 0.4]]);
        let out = carry_by_picks(&[&off, &on], SIZE, SIZE, &inner).unwrap();
        assert_eq!(out[0], Carried::Unplaced);
        assert!(matches!(out[1], Carried::Redrawn(_)), "{out:?}");
        // A route line's start alone has nothing to carry; a pin's does.
        let dot = line(vec![[0.5, 0.5]]);
        let one = pin(vec![[0.5, 0.5]]);
        let out = carry_by_picks(&[&dot, &one], SIZE, SIZE, &picks(&CORNERS)).unwrap();
        assert_eq!(out[0], Carried::Unplaced);
        let Carried::Redrawn(got) = &out[1] else {
            panic!("{out:?}")
        };
        assert!(got.is_pin() && got.approximate, "{got:?}");
        assert_eq!(got.points, vec![[0.5, 0.45]]);
    }

    #[test]
    fn spots_that_cant_give_a_view_change_are_refused() {
        let l = line(vec![[0.2, 0.8], [0.3, 0.2]]);
        let go = |p: &[(Pt, Pt)]| carry_by_picks(&[&l], SIZE, SIZE, p).unwrap_err();
        assert_eq!(go(&picks(&CORNERS[..3])), PickRefusal::TooFew);
        let many: Vec<Pt> = (0..13)
            .map(|i| {
                [
                    0.1 + 0.06 * f64::from(i),
                    if i % 2 == 0 { 0.1 } else { 0.9 },
                ]
            })
            .collect();
        assert_eq!(go(&picks(&many)), PickRefusal::TooMany);
        let mut out = picks(&CORNERS);
        out[2].1 = [1.2, 0.5];
        assert_eq!(go(&out), PickRefusal::OutOfFrame);
        let mut nan = picks(&CORNERS);
        nan[0].0 = [f64::NAN, 0.5];
        assert_eq!(go(&nan), PickRefusal::OutOfFrame);
        // Bunched in a corner, or three of four along one crack.
        let bunch = [[0.1, 0.1], [0.15, 0.1], [0.15, 0.14], [0.1, 0.14]];
        assert_eq!(go(&picks(&bunch)), PickRefusal::Bunched);
        let in_line = [[0.1, 0.1], [0.5, 0.5], [0.9, 0.9], [0.9, 0.1]];
        assert_eq!(go(&picks(&in_line)), PickRefusal::Bunched);
        // Bunched on the target only.
        let mut squashed = picks(&CORNERS);
        for (i, p) in squashed.iter_mut().enumerate() {
            p.1 = [0.5 + 0.01 * (i % 2) as f64, 0.5 + 0.01 * (i / 2) as f64];
        }
        assert_eq!(go(&squashed), PickRefusal::Bunched);
        // Mirrored: the pairs are in the wrong order on one photo.
        let mirrored: Vec<(Pt, Pt)> = CORNERS.iter().map(|&q| (q, [1.0 - q[0], q[1]])).collect();
        assert_eq!(go(&mirrored), PickRefusal::Folds);
        // A fifth spot picked on the wrong feature.
        let mut five = picks(&CORNERS);
        five.push(([0.5, 0.5], [0.75, 0.75]));
        match go(&five) {
            PickRefusal::Disagree(e) => assert!(e > MAX_PICK_ERROR, "{e}"),
            r => panic!("{r:?}"),
        }
        // Each refusal says what to do in words.
        assert!(
            PickRefusal::Bunched
                .to_string()
                .starts_with("spread the spots out")
        );
        assert!(
            PickRefusal::Disagree(0.1)
                .to_string()
                .contains("about 10% of the photo off")
        );
    }

    #[test]
    fn the_browser_samples_lines_as_finely_as_the_server() {
        assert!((Params::default().step - climbid_engine_lines::carry::STEP).abs() < f64::EPSILON);
    }
}
