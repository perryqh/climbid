//! The sidecar format, `climbid-engine/topo@1`: one JSON file per reference photo.
//!
//! Every coordinate is a fraction (0..=1) of the photo as it is shown upright,
//! that is after its EXIF orientation is applied. See `docs/annotation-format.md`.

use serde::{Deserialize, Serialize};

/// Schema tag every sidecar carries.
pub const SCHEMA: &str = "climbid-engine/topo@1";
/// The same format under the repo's old name; still read, never written.
pub const LEGACY_SCHEMAS: &[&str] = &["crag-sight/topo@1"];

/// A point as `[x, y]` fractions of the upright image, origin top left.
pub type Pt = [f64; 2];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sidecar {
    pub schema: String,
    pub photo: Photo,
    /// Optional polygon around the rock. The index builder keeps only features inside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rock_mask: Option<Vec<Pt>>,
    #[serde(default)]
    pub lines: Vec<Line>,
    /// RFC 3339 time of the last save.
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Photo {
    /// The photo file's name without its extension.
    pub id: String,
    /// Hex SHA-256 of the photo file's bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Upright width in pixels (EXIF orientation applied).
    pub width: u32,
    /// Upright height in pixels (EXIF orientation applied).
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<String>,
    /// `[lat, lng]` from the camera, if it had a fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps: Option<[f64; 2]>,
    /// `OpenBeta` area the photo was tagged with in Edit Mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_uuid: Option<String>,
    #[serde(default)]
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Used to build the index and as a source of route lines.
    #[default]
    Reference,
    /// Held out. Its lines are ground truth for scoring projected lines.
    Test,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// `OpenBeta` climb UUID, or `local:<slug>` for a climb `OpenBeta` doesn't list yet.
    pub climb_uuid: String,
    /// Name when drawn. For people reading the file; never used for joins.
    pub climb_name: String,
    /// Clicked control points, start first. One point alone is a start only
    /// (see [`Line::is_start_only`]).
    pub points: Vec<Pt>,
    /// Point-index ranges `[a, b]` whose segments are out of view (behind an arete, over a roof).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<[usize; 2]>,
    #[serde(default)]
    pub start: StartKind,
    #[serde(default)]
    pub end: EndKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartKind {
    #[default]
    Ground,
    Ledge,
    /// Starts from another climb's line.
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndKind {
    #[default]
    Top,
    Anchor,
    LowerOff,
    /// Goes on out of the photo.
    Continues,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub kind: MarkerKind,
    pub at: Pt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    Bolt,
    Anchor,
    Belay,
    Piton,
    Crux,
}

impl Line {
    /// A start only: one point where the climb starts, tapped at the crag. It
    /// tells the desk where to draw from; nothing draws or matches it yet.
    pub fn start_only(climb_uuid: &str, climb_name: &str, at: Pt) -> Self {
        Self {
            climb_uuid: climb_uuid.to_string(),
            climb_name: climb_name.to_string(),
            points: vec![at],
            hidden: vec![],
            start: StartKind::Ground,
            end: EndKind::Top,
            markers: vec![],
            note: String::new(),
        }
    }

    /// Just a start point, not drawn yet.
    pub fn is_start_only(&self) -> bool {
        self.points.len() == 1
    }

    /// Drawn: two points or more, so it can be shown, matched and spread.
    pub fn is_drawn(&self) -> bool {
        self.points.len() >= 2
    }
}

impl Sidecar {
    /// An empty sidecar for a photo, ready for lines.
    pub fn new(photo: Photo, updated_at: String) -> Self {
        Self {
            schema: SCHEMA.to_string(),
            photo,
            rock_mask: None,
            lines: Vec::new(),
            updated_at,
        }
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// Pretty JSON with each point on one line, so diffs of a sidecar stay readable.
    pub fn to_json_pretty(&self) -> String {
        let mut s = collapse_number_arrays(
            &serde_json::to_string_pretty(self).expect("sidecar serializes"),
        );
        s.push('\n');
        s
    }
}

/// Rewrites `[\n  1,\n  2\n]` (arrays holding only numbers) as `[1, 2]`.
fn collapse_number_arrays(pretty: &str) -> String {
    let b = pretty.as_bytes();
    let mut out = String::with_capacity(pretty.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'[' {
            let mut j = i + 1;
            while j < b.len()
                && matches!(
                    b[j],
                    b' ' | b'\n' | b',' | b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                )
            {
                j += 1;
            }
            if j < b.len() && b[j] == b']' && pretty[i + 1..j].bytes().any(|c| c.is_ascii_digit()) {
                let nums: Vec<&str> = pretty[i + 1..j].split(',').map(str::trim).collect();
                out.push('[');
                out.push_str(&nums.join(", "));
                out.push(']');
                i = j + 1;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_the_doc_example() {
        let text = r#"{
          "schema": "climbid-engine/topo@1",
          "photo": {"id": "p1", "width": 3064, "height": 4080, "role": "reference"},
          "rock_mask": [[0.05, 0.12], [0.96, 0.10], [0.98, 0.91]],
          "lines": [{
            "climb_uuid": "8d002171-91e2-571a-b168-d055a6ebeebc",
            "climb_name": "Big Flat Iron",
            "points": [[0.412, 0.884], [0.405, 0.71], [0.43, 0.52], [0.47, 0.31]],
            "hidden": [[2, 3]],
            "start": "ground",
            "end": "lower_off",
            "markers": [{"kind": "anchor", "at": [0.47, 0.31]}]
          }],
          "updated_at": "2026-12-04T03:10:00Z"
        }"#;
        let s = Sidecar::from_json(text).unwrap();
        assert_eq!(s.lines[0].end, EndKind::LowerOff);
        let pretty = s.to_json_pretty();
        assert!(pretty.contains("[0.412, 0.884]"), "{pretty}");
        assert!(
            pretty.contains("\"hidden\": [\n        [2, 3]\n      ]"),
            "{pretty}"
        );
        assert_eq!(Sidecar::from_json(&pretty).unwrap(), s);
    }

    #[test]
    fn a_start_only_line_round_trips_with_one_point() {
        let mut s = Sidecar::from_json(
            r#"{"schema": "climbid-engine/topo@1", "photo": {"id": "p", "width": 1, "height": 1},
                "updated_at": "x"}"#,
        )
        .unwrap();
        let l = Line::start_only(
            "8d002171-91e2-571a-b168-d055a6ebeebc",
            "Big Flat Iron",
            [0.4, 0.9],
        );
        assert!(l.is_start_only() && !l.is_drawn());
        s.lines.push(l);
        let back = Sidecar::from_json(&s.to_json_pretty()).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.lines[0].points, vec![[0.4, 0.9]]);
        let mut drawn = back.lines[0].clone();
        drawn.points.push([0.42, 0.5]);
        assert!(drawn.is_drawn() && !drawn.is_start_only());
    }

    #[test]
    fn rejects_unknown_fields() {
        let text = r#"{"schema": "climbid-engine/topo@1", "photo": {"id": "p", "width": 1, "height": 1},
                       "updated_at": "x", "colour": "red"}"#;
        assert!(Sidecar::from_json(text).is_err());
    }
}
