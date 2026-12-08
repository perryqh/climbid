//! Checks a sidecar on its own, against its photo file, and against a climbid-data pack.

use crate::format::{LEGACY_SCHEMAS, Line, Pt, SCHEMA, Sidecar};
use crate::pack::Pack;
use crate::photo::PhotoFacts;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Issue {
    pub level: Level,
    /// Where in the sidecar, like `lines[2].points[3]`.
    pub at: String,
    pub message: String,
}

/// What the sidecar is checked against, beyond itself.
#[derive(Default)]
pub struct Context<'a> {
    /// The sidecar's file name without `.json`. Must equal `photo.id`.
    pub file_stem: Option<&'a str>,
    /// Facts from the photo file, when it is at hand.
    pub photo: Option<&'a PhotoFacts>,
    /// The current climbid-data pack, to check climb IDs.
    pub pack: Option<&'a Pack>,
}

pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(|i| i.level == Level::Error)
}

pub fn validate(s: &Sidecar, ctx: &Context) -> Vec<Issue> {
    let mut out = Vec::new();
    let mut err = |at: String, m: String| {
        out.push(Issue {
            level: Level::Error,
            at,
            message: m,
        })
    };
    let mut issues_warn: Vec<Issue> = Vec::new();
    let mut warn = |at: String, m: String| {
        issues_warn.push(Issue {
            level: Level::Warning,
            at,
            message: m,
        })
    };

    if s.schema != SCHEMA && !LEGACY_SCHEMAS.contains(&s.schema.as_str()) {
        err(
            "schema".into(),
            format!("expected \"{SCHEMA}\", found \"{}\"", s.schema),
        );
    }

    // Photo.
    let p = &s.photo;
    if p.id.trim().is_empty() {
        err("photo.id".into(), "is empty".into());
    }
    if let Some(stem) = ctx.file_stem
        && stem != p.id
    {
        err(
            "photo.id".into(),
            format!("\"{}\" doesn't match the file name \"{stem}.json\"", p.id),
        );
    }
    if p.width == 0 || p.height == 0 {
        err("photo".into(), "width and height must be positive".into());
    }
    if let Some(f) = ctx.photo {
        if (p.width, p.height) != (f.width, f.height) {
            let hint = if (p.width, p.height) == (f.raw_width, f.raw_height) && f.orientation >= 5 {
                format!(
                    " (that's the sideways stored size; EXIF orientation {} turns it upright)",
                    f.orientation
                )
            } else {
                String::new()
            };
            err(
                "photo".into(),
                format!(
                    "size {}x{} doesn't match the upright photo {}x{}{hint}",
                    p.width, p.height, f.width, f.height
                ),
            );
        }
        if let Some(h) = &p.sha256
            && !h.eq_ignore_ascii_case(&f.sha256)
        {
            err(
                "photo.sha256".into(),
                "doesn't match the photo file; was it edited or replaced?".into(),
            );
        }
    }
    if let Some(a) = &p.area_uuid
        && !is_uuid(a)
    {
        err("photo.area_uuid".into(), format!("\"{a}\" is not a UUID"));
    }
    if let Some([lat, lng]) = p.gps
        && !((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng))
    {
        err(
            "photo.gps".into(),
            format!("[{lat}, {lng}] is not a valid [lat, lng]"),
        );
    }

    // Rock mask.
    if let Some(mask) = &s.rock_mask {
        if mask.len() < 3 {
            err(
                "rock_mask".into(),
                format!("needs at least 3 points, has {}", mask.len()),
            );
        }
        for (i, pt) in mask.iter().enumerate() {
            if !in_unit(pt) {
                err(format!("rock_mask[{i}]"), out_of_range(pt));
            }
        }
    }

    // Lines.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for (li, line) in s.lines.iter().enumerate() {
        let at = |rest: &str| format!("lines[{li}]{rest}");
        check_line(line, &at, &mut err);
        if let Some(first) = seen.insert(line.climb_uuid.as_str(), li) {
            err(
                at(".climb_uuid"),
                format!("climb already has a line at lines[{first}]; one line per climb per photo"),
            );
        }
        if let Some(pack) = ctx.pack {
            check_against_pack(line, s, pack, &at, &mut err, &mut warn);
        } else if line.climb_uuid.starts_with("local:") {
            warn(at(".climb_uuid"), "local climb, not in OpenBeta yet".into());
        }
    }

    out.extend(issues_warn);
    out
}

fn check_line(line: &Line, at: &dyn Fn(&str) -> String, err: &mut impl FnMut(String, String)) {
    let id = &line.climb_uuid;
    match id.strip_prefix("local:") {
        Some(slug) if !is_slug(slug) => err(
            at(".climb_uuid"),
            format!("\"{id}\": a local id is local:<lowercase-slug>"),
        ),
        Some(_) => {}
        None if !is_uuid(id) => err(
            at(".climb_uuid"),
            format!("\"{id}\" is not an OpenBeta UUID or local:<slug>"),
        ),
        None => {}
    }
    if line.climb_name.trim().is_empty() {
        err(at(".climb_name"), "is empty".into());
    }
    // One point is a start only: where the climb starts, tapped at the crag,
    // with the rest still to draw. Readers that draw or match lines skip it.
    if line.points.is_empty() {
        err(
            at(".points"),
            "needs at least 1 point (its start), has 0".into(),
        );
    }
    for (i, pt) in line.points.iter().enumerate() {
        if !in_unit(pt) {
            err(at(&format!(".points[{i}]")), out_of_range(pt));
        }
    }
    for w in line.points.windows(2).enumerate() {
        let (i, pair) = w;
        if pair[0] == pair[1] {
            err(
                at(&format!(".points[{}]", i + 1)),
                "repeats the point before it".into(),
            );
        }
    }
    let last = line.points.len().saturating_sub(1);
    let mut ranges = line.hidden.clone();
    ranges.sort();
    for (i, [a, b]) in line.hidden.iter().enumerate() {
        if a >= b || *b > last {
            err(
                at(&format!(".hidden[{i}]")),
                format!("[{a}, {b}] must be point indexes with {a} < {b} <= {last}"),
            );
        }
    }
    for w in ranges.windows(2) {
        if w[1][0] < w[0][1] {
            err(
                at(".hidden"),
                format!("ranges {:?} and {:?} overlap", w[0], w[1]),
            );
        }
    }
    for (i, m) in line.markers.iter().enumerate() {
        if !in_unit(&m.at) {
            err(at(&format!(".markers[{i}].at")), out_of_range(&m.at));
        }
    }
}

fn check_against_pack(
    line: &Line,
    s: &Sidecar,
    pack: &Pack,
    at: &dyn Fn(&str) -> String,
    err: &mut impl FnMut(String, String),
    warn: &mut impl FnMut(String, String),
) {
    if line.climb_uuid.starts_with("local:") {
        warn(at(".climb_uuid"), "local climb, not in OpenBeta yet".into());
        return;
    }
    let Some(c) = pack.climbs.get(&line.climb_uuid) else {
        err(
            at(".climb_uuid"),
            format!(
                "\"{}\" ({}) is not in the pack",
                line.climb_uuid, line.climb_name
            ),
        );
        return;
    };
    if c.name != line.climb_name {
        warn(
            at(".climb_name"),
            format!("pack now calls this climb \"{}\"", c.name),
        );
    }
    // A photo often spans neighbouring formations, so a climb anywhere under the
    // same crag (the photo area's parent) is fine.
    if let Some(area) = &s.photo.area_uuid
        && pack.areas.contains_key(area)
        && !pack.area_within(&c.area_uuid, pack.parent_or_self(area))
    {
        let name = |u: &str| {
            pack.areas
                .get(u)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| u.into())
        };
        warn(
            at(".climb_uuid"),
            format!(
                "\"{}\" is in {}, not in or next to the photo's area {}",
                c.name,
                name(&c.area_uuid),
                name(area)
            ),
        );
    }
}

fn in_unit(p: &Pt) -> bool {
    p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
}

fn out_of_range(p: &Pt) -> String {
    format!(
        "[{}, {}] is outside the image; coordinates are fractions from 0 to 1",
        p[0], p[1]
    )
}

/// 8-4-4-4-12 hex, the shape OpenBeta UUIDs have.
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| {
            p.len() == n
                && p.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        })
}

fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::*;
    use crate::pack::testing as pk;

    fn line(uuid: &str, name: &str) -> Line {
        Line {
            climb_uuid: uuid.into(),
            climb_name: name.into(),
            points: vec![[0.4, 0.9], [0.42, 0.6], [0.45, 0.3]],
            hidden: vec![],
            start: StartKind::Ground,
            end: EndKind::Top,
            markers: vec![],
            note: String::new(),
        }
    }

    fn sidecar() -> Sidecar {
        let mut s = Sidecar::new(
            Photo {
                id: "p1".into(),
                sha256: None,
                width: 30,
                height: 40,
                captured_at: None,
                gps: Some([43.41363, -89.71238]),
                area_uuid: Some(pk::FLATIRON.into()),
                role: Role::Reference,
            },
            "2026-12-03T00:00:00Z".into(),
        );
        s.lines.push(line(pk::BIG_FLAT_IRON, "Big Flat Iron"));
        s
    }

    fn errors(issues: &[Issue]) -> Vec<String> {
        issues
            .iter()
            .filter(|i| i.level == Level::Error)
            .map(|i| i.at.clone())
            .collect()
    }

    #[test]
    fn a_good_sidecar_passes() {
        let pack = Pack::from_connection(&pk::connection()).unwrap();
        let ctx = Context {
            file_stem: Some("p1"),
            photo: None,
            pack: Some(&pack),
        };
        assert_eq!(validate(&sidecar(), &ctx), vec![]);
    }

    #[test]
    fn accepts_the_pre_rename_schema_tag() {
        let mut s = sidecar();
        s.schema = "crag-sight/topo@1".into();
        let issues = validate(&s, &Context::default());
        assert!(issues.iter().all(|i| i.at != "schema"), "{issues:?}");
    }

    #[test]
    fn catches_shape_errors() {
        let mut s = sidecar();
        s.schema = "topo@0".into();
        s.lines[0].points[1] = [1.2, 0.5];
        s.lines[0].hidden = vec![[1, 3]];
        s.lines.push(line(pk::BIG_FLAT_IRON, "Big Flat Iron"));
        s.lines.push(line("not-a-uuid", "X"));
        s.lines.push(line("local:Bad Slug", "Y"));
        s.rock_mask = Some(vec![[0.0, 0.0], [1.0, 0.0]]);
        let issues = validate(
            &s,
            &Context {
                file_stem: Some("other"),
                ..Default::default()
            },
        );
        assert_eq!(
            errors(&issues),
            [
                "schema",
                "photo.id",
                "rock_mask",
                "lines[0].points[1]",
                "lines[0].hidden[0]",
                "lines[1].climb_uuid",
                "lines[2].climb_uuid",
                "lines[3].climb_uuid"
            ]
        );
    }

    #[test]
    fn a_start_only_line_passes() {
        let pack = Pack::from_connection(&pk::connection()).unwrap();
        let mut s = sidecar();
        s.lines[0].points = vec![[0.4, 0.9]];
        let ctx = Context {
            file_stem: Some("p1"),
            photo: None,
            pack: Some(&pack),
        };
        assert_eq!(validate(&s, &ctx), vec![]);
    }

    #[test]
    fn a_line_needs_at_least_its_start() {
        let mut s = sidecar();
        s.lines[0].points.clear();
        let issues = validate(&s, &Context::default());
        assert_eq!(errors(&issues), ["lines[0].points"]);
        assert_eq!(
            issues[0].message,
            "needs at least 1 point (its start), has 0"
        );
    }

    #[test]
    fn a_start_only_line_is_still_checked() {
        let mut s = sidecar();
        // Off the photo, and with a hidden range it has no segment for.
        s.lines[0].points = vec![[1.5, 0.9]];
        s.lines[0].hidden = vec![[0, 1]];
        // A start and a drawn line for one climb is still two lines.
        s.lines.push(line(pk::BIG_FLAT_IRON, "Big Flat Iron"));
        s.lines[1].points.truncate(1);
        assert_eq!(
            errors(&validate(&s, &Context::default())),
            [
                "lines[0].points[0]",
                "lines[0].hidden[0]",
                "lines[1].climb_uuid"
            ]
        );
        let mut nan = sidecar();
        nan.lines[0].points = vec![[f64::NAN, 0.5]];
        assert_eq!(
            errors(&validate(&nan, &Context::default())),
            ["lines[0].points[0]"]
        );
    }

    #[test]
    fn catches_overlapping_hidden_ranges() {
        let mut s = sidecar();
        s.lines[0].points.push([0.5, 0.1]);
        s.lines[0].hidden = vec![[0, 2], [1, 3]];
        assert_eq!(
            errors(&validate(&s, &Context::default())),
            ["lines[0].hidden"]
        );
    }

    #[test]
    fn photo_size_must_be_upright() {
        let facts = PhotoFacts::from_bytes(&crate::photo::testing::jpeg(30, 40, None)).unwrap();
        let ok = Context {
            photo: Some(&facts),
            ..Default::default()
        };
        assert_eq!(validate(&sidecar(), &ok), vec![]);

        let sideways =
            PhotoFacts::from_bytes(&crate::photo::testing::jpeg(40, 30, Some(6))).unwrap();
        let mut s = sidecar();
        (s.photo.width, s.photo.height) = (40, 30);
        let issues = validate(
            &s,
            &Context {
                photo: Some(&sideways),
                ..Default::default()
            },
        );
        assert!(
            issues[0].message.contains("EXIF orientation 6"),
            "{issues:?}"
        );
    }

    #[test]
    fn sha_mismatch_is_an_error() {
        let facts = PhotoFacts::from_bytes(&crate::photo::testing::jpeg(30, 40, None)).unwrap();
        let mut s = sidecar();
        s.photo.sha256 = Some("00".repeat(32));
        assert_eq!(
            errors(&validate(
                &s,
                &Context {
                    photo: Some(&facts),
                    ..Default::default()
                }
            )),
            ["photo.sha256"]
        );
    }

    #[test]
    fn pack_checks() {
        let pack = Pack::from_connection(&pk::connection()).unwrap();
        let mut s = sidecar();
        s.lines[0].climb_name = "Old Name".into();
        s.lines.push(line(pk::PEDESTAL_CLIMB, "Pedestal Route"));
        s.lines
            .push(line("11111111-2222-4333-8444-555555555555", "Gone"));
        s.lines.push(line("local:new-crack", "New Crack"));
        s.lines.push(line(pk::WEST_CLIMB, "Other Side"));
        let issues = validate(
            &s,
            &Context {
                pack: Some(&pack),
                ..Default::default()
            },
        );
        assert_eq!(errors(&issues), ["lines[2].climb_uuid"]);
        let warnings: Vec<_> = issues
            .iter()
            .filter(|i| i.level == Level::Warning)
            .map(|i| i.at.as_str())
            .collect();
        assert_eq!(
            warnings,
            [
                "lines[0].climb_name",
                "lines[3].climb_uuid",
                "lines[4].climb_uuid"
            ]
        );
    }

    #[test]
    fn neighbouring_formation_is_not_flagged_but_another_crag_is() {
        let pack = Pack::from_connection(&pk::connection()).unwrap();
        let mut s = sidecar();
        s.lines.push(line(pk::PEDESTAL_CLIMB, "Pedestal Route"));
        s.lines.push(line(pk::WEST_CLIMB, "Other Side"));
        let issues = validate(
            &s,
            &Context {
                pack: Some(&pack),
                ..Default::default()
            },
        );
        let msgs: Vec<_> = issues
            .iter()
            .map(|i| (i.at.as_str(), i.message.as_str()))
            .collect();
        assert!(
            !msgs.iter().any(|(at, _)| *at == "lines[1].climb_uuid"),
            "{msgs:?}"
        );
        assert!(
            msgs.contains(&(
                "lines[2].climb_uuid",
                "\"Other Side\" is in West Bluff, not in or next to the photo's area 4. Flatiron"
            )),
            "{msgs:?}"
        );
    }

    #[test]
    fn uuid_shape() {
        assert!(is_uuid(pk::BIG_FLAT_IRON));
        assert!(!is_uuid("8D002171-91E2-571A-B168-D055A6EBEEBC"));
        assert!(!is_uuid("8d002171"));
    }
}
