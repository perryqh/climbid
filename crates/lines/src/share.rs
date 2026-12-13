//! The share image's drawing, as a list of shapes (issue 145).
//!
//! The web app's "Share image" is the climber's photo with its route lines drawn
//! on, a numbered badge at the top of each line, a legend band under the photo
//! and the `ClimbID` mark. [`scene`] lays all of that out: where each line, dash,
//! badge, label and the mark go and how big they are, sized from the photo's
//! width so a 1600 px photo and a 900 px one look alike. The browser
//! (`web/app/share.js`, through `crates/lines-wasm`) only paints the shapes onto
//! a canvas over the photo. Text stays with the canvas: it draws the labels in
//! the phone's own font and cuts a label that is too long, which needs that
//! font's measurements, so a text shape carries its widest allowed width.
//!
//! [`Scene::to_json`] is what crosses into the browser. No I/O and no
//! dependencies, so the same layout can later be rasterised on the server.

use std::fmt::Write as _;

use crate::Pt;

/// Most climbs named under the photo; the rest are summed up in one line.
pub const LEGEND_MAX: usize = 10;

/// Colour of the legend band (the app's pine).
const BAND: &str = "#24382e";
/// Main text colour on the band.
const TEXT: &str = "#f3ece2";
/// Softer text colour on the band.
const TEXT_SOFT: &str = "#cfd8d2";
/// The halo under each line.
const HALO: &str = "rgba(0,0,0,.55)";
/// A badge's rim and its number.
const BADGE_RIM: &str = "rgba(0,0,0,.6)";
const BADGE_TEXT: &str = "#1c1915";

/// The app icon's paths (the favicon's), in its own 108 x 108 box.
const MARK_PIN: &str = "M54 84C54 84 30 62 30 46a24 24 0 0 1 48 0C78 62 54 84 54 84Z";
const MARK_PEAK: &str = "M38 58L48 36L54 42L60 30L70 58Z";
const MARK_ROUTE: &str = "M50 57C52 51 51 47 55 42S59 35 60 32";

/// One climb of an identify answer, in the order the answer lists them.
#[derive(Debug, Clone, PartialEq)]
pub struct Climb {
    /// What the legend says: the name, and the grade if there is one.
    pub label: String,
    /// Its colour, as on screen (any CSS colour).
    pub color: String,
    /// The drawn line in photo fractions; fewer than two points draws none.
    pub points: Vec<Pt>,
    /// Whether the line is approximate (tier `dashed`): drawn dashed.
    pub dashed: bool,
}

/// How a text shape sits on its point, as the canvas's `textAlign`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
}

/// Which part of a text shape sits on its point, as the canvas's `textBaseline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Baseline {
    Middle,
    Alphabetic,
}

/// One shape, in pixels of the share image (the photo at the top left).
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// A filled rectangle.
    Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        fill: &'static str,
    },
    /// A polyline with round joins and caps; `dash` is `[on, off]` when dashed.
    Line {
        points: Vec<Pt>,
        width: f64,
        color: String,
        dash: Option<[f64; 2]>,
    },
    /// A filled disc with a rim.
    Disc {
        cx: f64,
        cy: f64,
        r: f64,
        fill: String,
        rim: f64,
        rim_color: &'static str,
    },
    /// Text in the system UI font; cut with an ellipsis to `max` when given.
    Text {
        text: String,
        x: f64,
        y: f64,
        size: f64,
        bold: bool,
        align: Align,
        baseline: Baseline,
        fill: &'static str,
        max: Option<f64>,
    },
    /// An SVG path, mapped by the canvas transform `[a, b, c, d, e, f]`, then
    /// filled, or stroked with round caps `width` wide (in path units).
    Path {
        d: String,
        transform: [f64; 6],
        fill: Option<&'static str>,
        stroke: Option<(&'static str, f64)>,
    },
}

/// The share image: its size and its shapes, painted in order over the photo.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub width: f64,
    pub height: f64,
    pub shapes: Vec<Shape>,
}

/// The share image for a `width` x `height` photo of `area` (the wall's name, if
/// the answer has one) with these `climbs`: the photo as it is, its lines and
/// badges, then a legend band under it.
#[must_use]
pub fn scene(width: f64, height: f64, area: Option<&str>, climbs: &[Climb]) -> Scene {
    let (w, h) = (width, height);
    // Everything is sized from the photo's width.
    let u = w / 400.0;
    let listed = &climbs[..climbs.len().min(LEGEND_MAX)];
    let more = climbs.len() - listed.len();
    let row = 15.0 * u;
    let pad = 10.0 * u;
    let area = area.filter(|a| !a.is_empty());
    let head = if area.is_some() { 18.0 * u } else { 0.0 };
    #[allow(clippy::cast_precision_loss)] // a handful of rows
    let rows = (listed.len() + usize::from(more > 0)) as f64;
    let band = 2.0f64
        .mul_add(pad, head + (rows * row).max(22.0 * u))
        .ceil();
    let mut shapes = Vec::new();

    // The lines, as on screen: a dark halo under each colour, dashed where approximate.
    for (n, c) in climbs.iter().enumerate() {
        // A boulder problem's pin with no top-out: its number where it starts.
        if let [[x, y]] = c.points[..] {
            badge(
                &mut shapes,
                n + 1,
                &c.color,
                x * w,
                (y * h).max(8.0 * u),
                7.0 * u,
            );
            continue;
        }
        if c.points.len() < 2 {
            continue;
        }
        let pts: Vec<Pt> = c.points.iter().map(|p| [p[0] * w, p[1] * h]).collect();
        shapes.push(Shape::Line {
            points: pts.clone(),
            width: 2.6 * u,
            color: HALO.into(),
            dash: None,
        });
        let dash = c.dashed.then_some([5.0 * u, 4.0 * u]);
        shapes.push(Shape::Line {
            points: pts.clone(),
            width: 1.5 * u,
            color: c.color.clone(),
            dash,
        });
        // Its number at the top of the line, where the climb ends.
        let top = pts
            .iter()
            .copied()
            .reduce(|a, b| if b[1] < a[1] { b } else { a });
        if let Some([tx, ty]) = top {
            badge(&mut shapes, n + 1, &c.color, tx, ty.max(8.0 * u), 7.0 * u);
        }
    }

    // The legend band, with room on the right for the mark.
    shapes.push(Shape::Rect {
        x: 0.0,
        y: h,
        w,
        h: band,
        fill: BAND,
    });
    let mark_w = 92.0 * u;
    let text_w = 2.0f64.mul_add(-pad, w) - mark_w;
    let mut y = h + pad;
    if let Some(area) = area {
        shapes.push(text(
            area,
            pad,
            y + head / 2.0,
            11.0 * u,
            true,
            TEXT,
            Some(text_w),
        ));
        y += head;
    }
    for (n, c) in listed.iter().enumerate() {
        badge(
            &mut shapes,
            n + 1,
            &c.color,
            6.0f64.mul_add(u, pad),
            y + row / 2.0,
            6.0 * u,
        );
        let max = 16.0f64.mul_add(-u, text_w);
        shapes.push(text(
            &c.label,
            16.0f64.mul_add(u, pad),
            y + row / 2.0,
            9.0 * u,
            false,
            TEXT,
            Some(max),
        ));
        y += row;
    }
    if more > 0 {
        let words = format!("and {more} more");
        shapes.push(text(
            &words,
            16.0f64.mul_add(u, pad),
            y + row / 2.0,
            8.5 * u,
            false,
            TEXT_SOFT,
            None,
        ));
    }
    mark(&mut shapes, w - pad - mark_w, h + band - pad - 22.0 * u, u);
    Scene {
        width: w,
        height: h + band,
        shapes,
    }
}

/// Left-aligned text centred on `y`.
fn text(
    words: &str,
    x: f64,
    y: f64,
    size: f64,
    bold: bool,
    fill: &'static str,
    max: Option<f64>,
) -> Shape {
    Shape::Text {
        text: words.into(),
        x,
        y,
        size,
        bold,
        align: Align::Left,
        baseline: Baseline::Middle,
        fill,
        max,
    }
}

/// A numbered disc in a climb's colour, centred on (`cx`, `cy`).
fn badge(shapes: &mut Vec<Shape>, n: usize, color: &str, cx: f64, cy: f64, r: f64) {
    shapes.push(Shape::Disc {
        cx,
        cy,
        r,
        fill: color.into(),
        rim: r / 4.0,
        rim_color: BADGE_RIM,
    });
    shapes.push(Shape::Text {
        text: n.to_string(),
        x: cx,
        y: r.mul_add(0.05, cy),
        size: r * 1.15,
        bold: true,
        align: Align::Center,
        baseline: Baseline::Middle,
        fill: BADGE_TEXT,
        max: None,
    });
}

/// The `ClimbID` mark, 92u x 22u from (`left`, `top`): the icon, the name and the address.
fn mark(shapes: &mut Vec<Shape>, left: f64, top: f64, u: f64) {
    let s = 22.0 * u;
    let identity = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    shapes.push(Shape::Path {
        d: round_rect(left, top, s, s, 5.0 * u),
        transform: identity,
        fill: Some(TEXT),
        stroke: None,
    });
    // The icon's 108 box, centred in the tile at 48% of its size per 32 units.
    let k = 0.48 * s / 32.0;
    let icon = [
        k,
        0.0,
        0.0,
        k,
        54.0f64.mul_add(-k, left + s / 2.0),
        53.0f64.mul_add(-k, top + s / 2.0 + 0.3 * u),
    ];
    shapes.push(Shape::Path {
        d: MARK_PIN.into(),
        transform: icon,
        fill: Some(BAND),
        stroke: None,
    });
    shapes.push(Shape::Path {
        d: MARK_PEAK.into(),
        transform: icon,
        fill: Some("#e8c4a0"),
        stroke: None,
    });
    shapes.push(Shape::Path {
        d: MARK_ROUTE.into(),
        transform: icon,
        fill: None,
        stroke: Some(("#c24e2f", 3.6)),
    });
    let x = 5.0f64.mul_add(u, left + s);
    for (words, dy, size, bold, fill) in [
        ("ClimbID", 10.0_f64, 10.0, true, TEXT),
        ("climbid.app", 20.0, 7.5, false, TEXT_SOFT),
    ] {
        shapes.push(Shape::Text {
            text: words.into(),
            x,
            y: dy.mul_add(u, top),
            size: size * u,
            bold,
            align: Align::Left,
            baseline: Baseline::Alphabetic,
            fill,
            max: None,
        });
    }
}

/// An SVG path for a rectangle with rounded corners of radius `r`.
fn round_rect(l: f64, t: f64, w: f64, h: f64, r: f64) -> String {
    let (n, rr) = (num, num(r));
    format!(
        "M{} {}H{}A{rr} {rr} 0 0 1 {} {}V{}A{rr} {rr} 0 0 1 {} {}H{}A{rr} {rr} 0 0 1 {} {}V{}A{rr} {rr} 0 0 1 {} {}Z",
        n(l + r),
        n(t),
        n(l + w - r),
        n(l + w),
        n(t + r),
        n(t + h - r),
        n(l + w - r),
        n(t + h),
        n(l + r),
        n(l),
        n(t + h - r),
        n(t + r),
        n(l + r),
        n(t),
    )
}

/// A number for the JSON and the paths: to 0.01 px, which no canvas can show,
/// so the scene is small and stable. Not-a-number and infinities give 0.
fn num(v: f64) -> String {
    if v.is_finite() {
        let r = (v * 100.0).round() / 100.0;
        // -0 reads as 0.
        format!("{}", if r == 0.0 { 0.0 } else { r })
    } else {
        "0".into()
    }
}

/// `s` as a JSON string.
fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_nums(out: &mut String, vs: &[f64]) {
    out.push('[');
    for (i, v) in vs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&num(*v));
    }
    out.push(']');
}

impl Scene {
    /// The scene as JSON, what `share.js` paints:
    /// `{"width", "height", "shapes": [{"shape": "rect" | "line" | "disc" | "text" | "path", ...}]}`,
    /// with the fields of [`Shape`] (a line's points as `[[x, y], ...]`, a
    /// path's stroke as `"stroke"` and `"stroke_width"`). Optional fields are
    /// left out when empty.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut o = String::with_capacity(256 + 160 * self.shapes.len());
        let _ = write!(
            o,
            "{{\"width\":{},\"height\":{},\"shapes\":[",
            num(self.width),
            num(self.height)
        );
        for (i, s) in self.shapes.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push('\n');
            shape_json(&mut o, s);
        }
        o.push_str("\n]}");
        o
    }
}

fn shape_json(o: &mut String, s: &Shape) {
    match s {
        Shape::Rect { x, y, w, h, fill } => {
            let _ = write!(
                o,
                "{{\"shape\":\"rect\",\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"fill\":",
                num(*x),
                num(*y),
                num(*w),
                num(*h)
            );
            json_str(o, fill);
        }
        Shape::Line {
            points,
            width,
            color,
            dash,
        } => {
            o.push_str("{\"shape\":\"line\",\"points\":[");
            for (i, p) in points.iter().enumerate() {
                if i > 0 {
                    o.push(',');
                }
                json_nums(o, p);
            }
            let _ = write!(o, "],\"width\":{},\"color\":", num(*width));
            json_str(o, color);
            if let Some(d) = dash {
                o.push_str(",\"dash\":");
                json_nums(o, d);
            }
        }
        Shape::Disc {
            cx,
            cy,
            r,
            fill,
            rim,
            rim_color,
        } => {
            let _ = write!(
                o,
                "{{\"shape\":\"disc\",\"cx\":{},\"cy\":{},\"r\":{},\"fill\":",
                num(*cx),
                num(*cy),
                num(*r)
            );
            json_str(o, fill);
            let _ = write!(o, ",\"rim\":{},\"rim_color\":", num(*rim));
            json_str(o, rim_color);
        }
        Shape::Text {
            text,
            x,
            y,
            size,
            bold,
            align,
            baseline,
            fill,
            max,
        } => {
            o.push_str("{\"shape\":\"text\",\"text\":");
            json_str(o, text);
            let align = match align {
                Align::Left => "left",
                Align::Center => "center",
            };
            let baseline = match baseline {
                Baseline::Middle => "middle",
                Baseline::Alphabetic => "alphabetic",
            };
            let _ = write!(
                o,
                ",\"x\":{},\"y\":{},\"size\":{},\"bold\":{bold},\"align\":\"{align}\",\"baseline\":\"{baseline}\",\"fill\":",
                num(*x),
                num(*y),
                num(*size)
            );
            json_str(o, fill);
            if let Some(m) = max {
                let _ = write!(o, ",\"max\":{}", num(*m));
            }
        }
        Shape::Path {
            d,
            transform,
            fill,
            stroke,
        } => {
            o.push_str("{\"shape\":\"path\",\"d\":");
            json_str(o, d);
            // The transform's scale needs more than 0.01 to keep the icon's size.
            o.push_str(",\"transform\":[");
            for (i, v) in transform.iter().enumerate() {
                if i > 0 {
                    o.push(',');
                }
                let _ = write!(
                    o,
                    "{}",
                    if v.is_finite() {
                        (v * 1e4).round() / 1e4
                    } else {
                        0.0
                    }
                );
            }
            o.push(']');
            if let Some(f) = fill {
                o.push_str(",\"fill\":");
                json_str(o, f);
            }
            if let Some((c, wd)) = stroke {
                o.push_str(",\"stroke\":");
                json_str(o, c);
                let _ = write!(o, ",\"stroke_width\":{}", num(*wd));
            }
        }
    }
    o.push('}');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn climb(label: &str, points: &[Pt], dashed: bool) -> Climb {
        Climb {
            label: label.into(),
            color: "#f97316".into(),
            points: points.to_vec(),
            dashed,
        }
    }

    fn lines(s: &Scene) -> Vec<&Shape> {
        s.shapes
            .iter()
            .filter(|s| matches!(s, Shape::Line { .. }))
            .collect()
    }

    fn texts(s: &Scene) -> Vec<&str> {
        s.shapes
            .iter()
            .filter_map(|s| match s {
                Shape::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_line_is_a_halo_then_its_colour_in_pixels() {
        let s = scene(
            800.0,
            600.0,
            None,
            &[climb("A", &[[0.25, 0.5], [0.5, 0.25]], false)],
        );
        let l = lines(&s);
        assert_eq!(l.len(), 2);
        let Shape::Line {
            points,
            width,
            color,
            dash,
        } = l[0]
        else {
            unreachable!()
        };
        assert_eq!(points, &vec![[200.0, 300.0], [400.0, 150.0]]);
        assert!((width - 5.2).abs() < 1e-9, "2.6u at u = 2");
        assert_eq!(color, HALO);
        assert_eq!(*dash, None);
        let Shape::Line {
            width, color, dash, ..
        } = l[1]
        else {
            unreachable!()
        };
        assert!((width - 3.0).abs() < 1e-9);
        assert_eq!(color, "#f97316");
        assert_eq!(*dash, None);
    }

    #[test]
    fn a_pin_with_one_point_is_its_badge_where_it_starts() {
        let s = scene(400.0, 300.0, None, &[climb("A", &[[0.5, 0.5]], false)]);
        assert_eq!(lines(&s).len(), 0);
        let disc = s
            .shapes
            .iter()
            .find_map(|s| match s {
                Shape::Disc { cx, cy, fill, .. } if fill == "#f97316" => Some((*cx, *cy)),
                _ => None,
            })
            .unwrap();
        assert_eq!(disc, (200.0, 150.0));
    }

    #[test]
    fn an_approximate_line_is_dashed_but_its_halo_is_not() {
        let s = scene(
            400.0,
            300.0,
            None,
            &[climb("A", &[[0.1, 0.9], [0.2, 0.1]], true)],
        );
        let l = lines(&s);
        assert!(matches!(l[0], Shape::Line { dash: None, .. }));
        assert!(matches!(
            l[1],
            Shape::Line {
                dash: Some([5.0, 4.0]),
                ..
            }
        ));
    }

    #[test]
    fn the_badge_sits_at_the_top_of_the_line_but_inside_the_photo() {
        let s = scene(
            400.0,
            300.0,
            None,
            &[climb("A", &[[0.1, 0.9], [0.3, 0.2], [0.2, 0.5]], false)],
        );
        let Some(Shape::Disc { cx, cy, r, .. }) =
            s.shapes.iter().find(|s| matches!(s, Shape::Disc { .. }))
        else {
            panic!("no badge")
        };
        assert_eq!((*cx, *cy, *r), (120.0, 60.0, 7.0));
        let s = scene(
            400.0,
            300.0,
            None,
            &[climb("A", &[[0.1, 0.9], [0.3, 0.0]], false)],
        );
        let Some(Shape::Disc { cy, .. }) =
            s.shapes.iter().find(|s| matches!(s, Shape::Disc { .. }))
        else {
            panic!("no badge")
        };
        assert!((cy - 8.0).abs() < 1e-9, "kept 8u down from the top edge");
    }

    #[test]
    fn a_climb_without_a_line_is_only_in_the_legend() {
        let s = scene(
            400.0,
            300.0,
            None,
            &[climb("A", &[], false), climb("B", &[], false)],
        );
        assert_eq!(lines(&s).len(), 0);
        assert_eq!(texts(&s), ["1", "A", "2", "B", "ClimbID", "climbid.app"]);
    }

    #[test]
    fn badges_are_numbered_in_answer_order_on_lines_and_legend() {
        let a = climb("A", &[[0.1, 0.9], [0.1, 0.1]], false);
        let b = climb("B", &[[0.6, 0.9], [0.6, 0.1]], true);
        let s = scene(400.0, 300.0, Some("Wall"), &[a, b]);
        assert_eq!(
            texts(&s),
            [
                "1",
                "2",
                "Wall",
                "1",
                "A",
                "2",
                "B",
                "ClimbID",
                "climbid.app"
            ]
        );
    }

    #[test]
    fn the_band_fits_the_rows_and_the_rest_are_summed_up() {
        let many: Vec<Climb> = (0..13)
            .map(|i| climb(&format!("C{i}"), &[], false))
            .collect();
        let s = scene(400.0, 300.0, Some("Wall"), &many);
        // pad 10 x 2 + head 18 + 11 rows x 15.
        assert_eq!(s.height, 300.0 + 203.0);
        let t = texts(&s);
        assert!(t.contains(&"C9") && !t.contains(&"C10"));
        assert!(t.contains(&"and 3 more"));
        // With nothing to list the band still holds the mark: 2 pad + 22u.
        assert_eq!(scene(400.0, 300.0, None, &[]).height, 342.0);
    }

    #[test]
    fn everything_scales_with_the_photo_width() {
        let c = [climb("A", &[[0.2, 0.9], [0.3, 0.1]], true)];
        let small = scene(400.0, 300.0, Some("W"), &c);
        let big = scene(1600.0, 1200.0, Some("W"), &c);
        assert_eq!(big.height, small.height * 4.0);
        let (Some(Shape::Disc { r: r1, .. }), Some(Shape::Disc { r: r4, .. })) = (
            small
                .shapes
                .iter()
                .find(|s| matches!(s, Shape::Disc { .. })),
            big.shapes.iter().find(|s| matches!(s, Shape::Disc { .. })),
        ) else {
            panic!("no badges")
        };
        assert!((r4 / r1 - 4.0).abs() < 1e-9);
    }

    #[test]
    fn labels_carry_their_room_and_the_wall_name_is_left_out_when_empty() {
        let s = scene(400.0, 300.0, Some(""), &[climb("A", &[], false)]);
        let maxes: Vec<Option<f64>> = s
            .shapes
            .iter()
            .filter_map(|s| match s {
                Shape::Text { text, max, .. } if text == "A" => Some(*max),
                _ => None,
            })
            .collect();
        // 400 - 2 x 10 pad - 92 mark - 16 badge.
        assert_eq!(maxes, [Some(272.0)]);
        assert_eq!(s.height, 342.0);
    }

    #[test]
    fn numbers_are_short_and_never_invalid_json() {
        assert_eq!(num(1.0), "1");
        assert_eq!(num(12.345_678), "12.35");
        assert_eq!(num(-0.001), "0");
        assert_eq!(num(f64::NAN), "0");
        assert_eq!(num(f64::INFINITY), "0");
    }

    #[test]
    fn strings_are_escaped() {
        let mut o = String::new();
        json_str(&mut o, "a \"b\" \\ c\n\u{1}é");
        assert_eq!(o, r#""a \"b\" \\ c\n\u0001é""#);
    }

    #[test]
    fn round_rect_path() {
        assert_eq!(
            round_rect(0.0, 0.0, 10.0, 10.0, 2.0),
            "M2 0H8A2 2 0 0 1 10 2V8A2 2 0 0 1 8 10H2A2 2 0 0 1 0 8V2A2 2 0 0 1 2 0Z"
        );
    }
}
