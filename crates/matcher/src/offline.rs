//! Offline identify (issue 167): one crag's reference photos packed into a
//! bundle the phone downloads, and identify run against the bundles it holds.
//!
//! A bundle holds what [`crate::identify::identify`] reads from each reference
//! photo, and no more: its id, wall, GPS fix, lines and features (after its rock
//! mask, exactly as the server holds them). It also holds the server's thresholds
//! and the names, grades and Mountain Project links the server fills answers in
//! with. So the phone runs the same function, with the same numbers and the same
//! thresholds, and shapes its answer with the same code ([`crate::answer`]) as the
//! server does. No photo, no pixels and no held-out photo is ever in one.
//!
//! Layout, little endian: magic `CIO1`, a `u32` header length, the header as
//! JSON ([`Header`]), then each reference's features as
//! [`Extracted::to_exact_bytes`], in the header's order, each as long as its
//! `feature_bytes` says and followed by its shrunk copies' features (see
//! [`crate::identify::SCALES`]), each as long as `scaled_feature_bytes` says.

use crate::answer::{
    ClimbOut, ImageSize, Miss, PhotoStats, Shaped, SuggestionOut, retake_hint, shape,
};
use crate::identify::{Crop, Identification, Index, Reference, identify, identify_crops};
use crate::matcher::Extracted;
use crate::transfer::Params;
use climbid_engine_topo::format::{EndKind, Line, Photo, Role, SCHEMA, Sidecar};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The header's `format`. A phone refuses any other, and downloads again.
pub const FORMAT: &str = "climbid-offline@2";
const MAGIC: &[u8; 4] = b"CIO1";
/// The largest header a phone reads: far more than any crag needs.
pub const MAX_HEADER: usize = 16 << 20;

/// Everything in a bundle but the features.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub format: String,
    /// The crag: the parent area of its walls, as the coverage page groups them.
    pub crag_uuid: String,
    pub crag_name: String,
    /// Changes whenever anything identify reads from the crag changes.
    pub version: String,
    /// RFC 3339 time the server built it.
    pub built_at: String,
    /// The server's [`crate::identify::RADIUS_M`] and thresholds.
    pub radius_m: f64,
    pub params: Params,
    pub references: Vec<ReferenceMeta>,
    /// Names of the walls the references show, by area uuid.
    pub areas: BTreeMap<String, String>,
    /// Grade and Mountain Project link of each climb with a line, by climb uuid.
    pub climbs: BTreeMap<String, ClimbFacts>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceMeta {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps: Option<[f64; 2]>,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<Line>,
    /// Length of its features in the bundle.
    pub feature_bytes: usize,
    /// Length of each shrunk copy's features, in [`crate::identify::SCALES`] order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scaled_feature_bytes: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClimbFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mountain_project_url: Option<String>,
}

/// Packs `references` into a bundle, each under the id given with it (the
/// server gives opaque ones, so photo names stay on the server).
/// `header.references` is filled in here; whatever it held is replaced.
pub fn encode(mut header: Header, references: &[(String, &Reference)]) -> Vec<u8> {
    let features: Vec<Vec<u8>> = references
        .iter()
        .map(|(_, r)| r.features.to_exact_bytes())
        .collect();
    let scaled: Vec<Vec<Vec<u8>>> = references
        .iter()
        .map(|(_, r)| r.scaled.iter().map(Extracted::to_exact_bytes).collect())
        .collect();
    header.references = references
        .iter()
        .zip(features.iter().zip(&scaled))
        .map(|((id, r), (f, sc))| ReferenceMeta {
            id: id.clone(),
            area_uuid: r.sidecar.photo.area_uuid.clone(),
            gps: r.sidecar.photo.gps,
            width: r.sidecar.photo.width,
            height: r.sidecar.photo.height,
            lines: r.sidecar.lines.iter().map(identify_part).collect(),
            feature_bytes: f.len(),
            scaled_feature_bytes: sc.iter().map(Vec::len).collect(),
        })
        .collect();
    let json = serde_json::to_vec(&header).expect("a header serializes");
    let body = features.iter().map(Vec::len).sum::<usize>()
        + scaled.iter().flatten().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(8 + json.len() + body);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(
        &u32::try_from(json.len())
            .expect("header under 4 GB")
            .to_le_bytes(),
    );
    out.extend_from_slice(&json);
    for (f, sc) in features.iter().zip(&scaled) {
        out.extend_from_slice(f);
        for s in sc {
            out.extend_from_slice(s);
        }
    }
    out
}

/// The part of a line identify reads: its climb, shape, points and hidden
/// stretches, whether a pin is approximate, and how it starts (an answer names
/// a sit start). Notes, markers and end kinds stay on the server.
fn identify_part(l: &Line) -> Line {
    Line {
        climb_uuid: l.climb_uuid.clone(),
        climb_name: l.climb_name.clone(),
        shape: l.shape,
        points: l.points.clone(),
        hidden: l.hidden.clone(),
        start: l.start,
        end: EndKind::default(),
        markers: vec![],
        note: String::new(),
        approximate: l.approximate,
    }
}

/// A bundle read back: its header, and its references as identify takes them.
pub struct Bundle {
    pub header: Header,
    pub references: Vec<Reference>,
}

/// Why a bundle couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadBundle(pub String);

impl std::fmt::Display for BadBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not a usable offline bundle: {}", self.0)
    }
}

impl std::error::Error for BadBundle {}

/// Reads a bundle from [`encode`], checking every length.
pub fn decode(b: &[u8]) -> Result<Bundle, BadBundle> {
    let bad = |m: &str| BadBundle(m.to_string());
    if b.len() < 8 || &b[..4] != MAGIC {
        return Err(bad("wrong magic"));
    }
    let n = u32::from_le_bytes(b[4..8].try_into().expect("4 bytes")) as usize;
    if n > MAX_HEADER || b.len() < 8 + n {
        return Err(bad("header length"));
    }
    let header: Header =
        serde_json::from_slice(&b[8..8 + n]).map_err(|e| BadBundle(format!("header: {e}")))?;
    if header.format != FORMAT {
        return Err(BadBundle(format!("format {:?}", header.format)));
    }
    let mut at = 8 + n;
    let mut references = Vec::with_capacity(header.references.len());
    for m in &header.references {
        if m.scaled_feature_bytes.len() > crate::identify::SCALES.len() {
            return Err(BadBundle(format!("shrunk copies of {}", m.id)));
        }
        let mut take = |len: usize| -> Result<Extracted, BadBundle> {
            let end = at
                .checked_add(len)
                .filter(|&e| e <= b.len())
                .ok_or_else(|| bad("features run past the end"))?;
            let x = Extracted::from_exact_bytes(&b[at..end])
                .ok_or_else(|| BadBundle(format!("features of {}", m.id)))?;
            at = end;
            Ok(x)
        };
        let features = take(m.feature_bytes)?;
        let scaled = m
            .scaled_feature_bytes
            .iter()
            .map(|&len| take(len))
            .collect::<Result<Vec<_>, _>>()?;
        references.push(Reference {
            id: m.id.clone(),
            sidecar: Sidecar {
                schema: SCHEMA.to_string(),
                photo: Photo {
                    id: m.id.clone(),
                    sha256: None,
                    width: m.width,
                    height: m.height,
                    captured_at: None,
                    gps: m.gps,
                    area_uuid: m.area_uuid.clone(),
                    role: Role::Reference,
                    boulder: false,
                },
                // Already applied: the features are the ones inside it.
                rock_mask: None,
                lines: m.lines.clone(),
                updated_at: String::new(),
            },
            features,
            scaled,
        });
    }
    if at != b.len() {
        return Err(bad("bytes after the last reference"));
    }
    Ok(Bundle { header, references })
}

/// An answer made on the phone, shaped as the server's identify answer is (the
/// web contract's `IdentifyResponse`), with `on_phone` set. The phone keeps
/// nothing for the server, so there's no keep offer and `photo_kept` is false.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Answer {
    pub request_id: String,
    pub status: &'static str,
    pub image: ImageSize,
    pub area_uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_name: Option<String>,
    pub climbs: Vec<ClimbOut>,
    pub suggestions: Vec<SuggestionOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retake: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new_view: bool,
    pub photo_kept: bool,
    /// Always true: answered on the phone, from downloaded crags.
    pub on_phone: bool,
    /// The crags it was answered from, with each one's version and build time.
    pub crags: Vec<CragUsed>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CragUsed {
    pub crag_uuid: String,
    pub crag_name: String,
    pub version: String,
    pub built_at: String,
}

/// The crags a phone holds, as one index identify runs over.
#[derive(Default)]
pub struct Offline {
    headers: Vec<Header>,
    index: Index,
}

impl Offline {
    /// Adds a crag, replacing any older copy of it.
    pub fn add(&mut self, bundle: Bundle) {
        self.remove(&bundle.header.crag_uuid.clone());
        self.index.references.extend(bundle.references);
        self.headers.push(bundle.header);
    }

    /// Drops a crag. Returns whether it was there.
    pub fn remove(&mut self, crag_uuid: &str) -> bool {
        let Some(at) = self.headers.iter().position(|h| h.crag_uuid == crag_uuid) else {
            return false;
        };
        let h = self.headers.remove(at);
        let ids: Vec<&str> = h.references.iter().map(|r| r.id.as_str()).collect();
        self.index
            .references
            .retain(|r| !ids.contains(&r.id.as_str()));
        true
    }

    /// The crags held, in the order added.
    pub fn crags(&self) -> &[Header] {
        &self.headers
    }

    /// Whether any reference held lies within its crag's radius of `gps`: the
    /// phone can answer here without the server.
    pub fn covers(&self, gps: [f64; 2]) -> bool {
        let radius = self.radius_m();
        self.index.references.iter().any(|r| {
            r.sidecar
                .photo
                .gps
                .is_some_and(|g| climbid_engine_topo::geo::metres(g, gps) <= radius)
        })
    }

    /// The radius and thresholds identify runs with: the newest crag's, since
    /// they all come from one server.
    fn radius_m(&self) -> f64 {
        self.headers
            .last()
            .map_or(crate::identify::RADIUS_M, |h| h.radius_m)
    }

    fn params(&self) -> Params {
        self.headers
            .last()
            .map_or_else(Params::default, |h| h.params.clone())
    }

    /// Identifies `query` against every crag held, and answers as the server
    /// would from the same references: [`identify`], [`shape`], [`retake_hint`],
    /// then the names, grades and links the server's pack would add.
    pub fn identify(
        &self,
        query: &Extracted,
        gps: Option<[f64; 2]>,
        accuracy_m: Option<f64>,
    ) -> Answer {
        let (radius_m, p) = (self.radius_m(), self.params());
        let id = identify(&self.index, query, gps, &[], radius_m, &p);
        let image = ImageSize {
            width: query.width,
            height: query.height,
        };
        self.answer(&id, image, PhotoStats::of(query), gps, accuracy_m)
    }

    /// Looks closer, as the server's crops request does ([`identify_crops`]).
    /// `image` is the whole photo's size at the first crop's resolution.
    pub fn identify_crops(
        &self,
        crops: &[Crop],
        gps: Option<[f64; 2]>,
        accuracy_m: Option<f64>,
    ) -> Answer {
        let (radius_m, p) = (self.radius_m(), self.params());
        let id = identify_crops(&self.index, crops, gps, &[], radius_m, &p);
        let image = crops.first().map_or(
            ImageSize {
                width: 0,
                height: 0,
            },
            |c| {
                let side = |v: u32, frac: f64| (f64::from(v) / frac).round() as u32;
                ImageSize {
                    width: side(c.features.width, c.rect[2]),
                    height: side(c.features.height, c.rect[3]),
                }
            },
        );
        let photo = PhotoStats::of_crops(crops.iter().map(|c| &c.features));
        self.answer(&id, image, photo, gps, accuracy_m)
    }

    fn answer(
        &self,
        id: &Identification,
        image: ImageSize,
        photo: PhotoStats,
        gps: Option<[f64; 2]>,
        accuracy_m: Option<f64>,
    ) -> Answer {
        let (radius_m, p) = (self.radius_m(), self.params());
        let shaped = shape(id, radius_m, &p);
        let retake = retake_hint(&Miss::of(id, &shaped, photo, gps, accuracy_m));
        let Shaped {
            status,
            new_view,
            area_uuid,
            mut climbs,
            mut suggestions,
        } = shaped;
        let area_name = |uuid: &str| self.headers.iter().find_map(|h| h.areas.get(uuid).cloned());
        for c in &mut climbs {
            let facts = self
                .headers
                .iter()
                .find_map(|h| h.climbs.get(&c.climb_uuid))
                .cloned()
                .unwrap_or_default();
            c.grade = facts.grade;
            c.mountain_project_url = facts.mountain_project_url;
        }
        for s in &mut suggestions {
            s.name = area_name(&s.area_uuid);
        }
        Answer {
            request_id: "phone".to_string(),
            status,
            image,
            area_name: area_uuid.as_deref().and_then(area_name),
            area_uuid,
            climbs,
            suggestions,
            retake,
            new_view,
            photo_kept: false,
            on_phone: true,
            crags: self
                .headers
                .iter()
                .map(|h| CragUsed {
                    crag_uuid: h.crag_uuid.clone(),
                    crag_name: h.crag_name.clone(),
                    version: h.version.clone(),
                    built_at: h.built_at.clone(),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::tests_support::texture;

    fn reference(id: &str, area: &str, gps: [f64; 2], seed: u64) -> Reference {
        let mut features = Extracted::from_image(texture(480, 360, seed)).unwrap();
        features.retain(|p| p[1] > 0.05);
        let scaled = crate::identify::SCALES
            .iter()
            .map(|&s| {
                let mut x = Extracted::shrunk(&texture(480, 360, seed), s).unwrap();
                x.retain(|p| p[1] > 0.05);
                x
            })
            .collect();
        Reference {
            id: id.to_string(),
            sidecar: serde_json::from_value(serde_json::json!({
                "schema": SCHEMA,
                "photo": {"id": id, "width": 480, "height": 360, "gps": gps, "area_uuid": area,
                          "sha256": "ab", "captured_at": "2026-12-02T10:00:00Z"},
                "rock_mask": [[0.0, 0.05], [1.0, 0.05], [1.0, 1.0], [0.0, 1.0]],
                "lines": [{"climb_uuid": format!("climb-{id}"), "climb_name": format!("Climb {id}"),
                           "points": [[0.3, 0.9], [0.35, 0.5], [0.4, 0.15]], "hidden": [[0, 1]],
                           "note": "private note", "end": "anchor",
                           "markers": [{"kind": "bolt", "at": [0.33, 0.7]}]}],
                "updated_at": "2026-12-02T11:00:00Z"
            }))
            .unwrap(),
            features,
            scaled,
        }
    }

    fn header(crag: &str) -> Header {
        Header {
            format: FORMAT.to_string(),
            crag_uuid: crag.to_string(),
            crag_name: format!("Crag {crag}"),
            version: "v1".to_string(),
            built_at: "2026-12-11T00:00:00Z".to_string(),
            radius_m: crate::identify::RADIUS_M,
            params: Params::default(),
            references: vec![],
            areas: BTreeMap::from([("wall-a".to_string(), "Wall A".to_string())]),
            climbs: BTreeMap::from([(
                "climb-a".to_string(),
                ClimbFacts {
                    grade: Some("5.8".to_string()),
                    mountain_project_url: Some(
                        "https://www.mountainproject.com/route/1".to_string(),
                    ),
                },
            )]),
        }
    }

    const AT: [f64; 2] = [43.42, -89.72];

    /// Each reference under its own id.
    fn named<'a>(refs: &[&'a Reference]) -> Vec<(String, &'a Reference)> {
        refs.iter().map(|r| (r.id.clone(), *r)).collect()
    }

    #[test]
    fn a_bundle_round_trips_references_exactly() {
        let (a, b) = (
            reference("a", "wall-a", AT, 1),
            reference("b", "wall-b", AT, 2),
        );
        let bytes = encode(header("crag"), &named(&[&a, &b]));
        let back = decode(&bytes).unwrap();
        assert_eq!(back.header.references.len(), 2);
        for (r, o) in back.references.iter().zip([&a, &b]) {
            assert_eq!(r.id, o.id);
            assert_eq!(r.features.to_exact_bytes(), o.features.to_exact_bytes());
            assert_eq!(r.scaled.len(), crate::identify::SCALES.len());
            for (x, y) in r.scaled.iter().zip(&o.scaled) {
                assert_eq!(x.to_exact_bytes(), y.to_exact_bytes());
                assert!(x.width < o.features.width);
            }
            assert_eq!(r.sidecar.lines.len(), o.sidecar.lines.len());
            assert_eq!(r.sidecar.lines[0].points, o.sidecar.lines[0].points);
            assert_eq!(r.sidecar.lines[0].climb_uuid, o.sidecar.lines[0].climb_uuid);
            assert_eq!(r.sidecar.photo.gps, o.sidecar.photo.gps);
            assert_eq!(r.sidecar.photo.area_uuid, o.sidecar.photo.area_uuid);
        }
    }

    #[test]
    fn a_bundle_leaves_out_photo_hashes_times_and_the_rock_mask() {
        let a = reference("a", "wall-a", AT, 1);
        let bytes = encode(header("crag"), &named(&[&a]));
        let text = String::from_utf8_lossy(&bytes);
        for absent in [
            "sha256",
            "captured_at",
            "rock_mask",
            "updated_at",
            "2026-12-02",
            "private note",
            "markers",
            "anchor",
        ] {
            assert!(!text.contains(absent), "{absent} leaked into the bundle");
        }
        // Hidden stretches change how a line is drawn, so they stay.
        assert_eq!(
            decode(&bytes).unwrap().references[0].sidecar.lines[0].hidden,
            [[0, 1]]
        );
    }

    #[test]
    fn decode_refuses_damaged_bundles() {
        let a = reference("a", "wall-a", AT, 1);
        let bytes = encode(header("crag"), &named(&[&a]));
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode(&[bytes.as_slice(), &[0]].concat()).is_err());
        assert!(decode(b"nope").is_err());
        let mut magic = bytes.clone();
        magic[0] = b'X';
        assert!(decode(&magic).is_err());
        let mut long = bytes.clone();
        long[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode(&long).is_err());
        let mut h = header("crag");
        h.format = "climbid-offline@1".to_string();
        let e = decode(&encode(h, &named(&[&a]))).err().unwrap();
        assert!(e.to_string().contains("format"), "{e}");
    }

    #[test]
    fn the_phone_answers_as_identify_does_over_the_same_references() {
        let (a, b) = (
            reference("a", "wall-a", AT, 1),
            reference("b", "wall-b", AT, 2),
        );
        let mut off = Offline::default();
        off.add(decode(&encode(header("crag"), &named(&[&a, &b]))).unwrap());
        // The photo of reference a, seen again.
        let query = Extracted::from_image(texture(480, 360, 1)).unwrap();
        let answer = off.identify(&query, Some(AT), Some(10.0));
        let index = Index {
            references: vec![a, b],
        };
        let direct = identify(
            &index,
            &query,
            Some(AT),
            &[],
            crate::identify::RADIUS_M,
            &Params::default(),
        );
        let shaped = shape(&direct, crate::identify::RADIUS_M, &Params::default());
        assert_eq!(answer.status, "match");
        assert_eq!(answer.status, shaped.status);
        assert_eq!(answer.area_uuid, shaped.area_uuid);
        assert_eq!(answer.area_name.as_deref(), Some("Wall A"));
        assert_eq!(answer.climbs.len(), shaped.climbs.len());
        let c = &answer.climbs[0];
        assert_eq!(c.climb_uuid, "climb-a");
        assert_eq!(c.grade.as_deref(), Some("5.8"));
        assert_eq!(c.line, shaped.climbs[0].line);
        assert!(answer.on_phone && !answer.photo_kept);
        assert_eq!(answer.retake, None);
        assert_eq!(answer.crags[0].crag_uuid, "crag");
        assert_eq!(
            (answer.image.width, answer.image.height),
            (query.width, query.height)
        );
    }

    #[test]
    fn the_phone_looks_closer_as_the_server_does() {
        let (a, b) = (
            reference("a", "wall-a", AT, 1),
            reference("b", "wall-b", AT, 2),
        );
        let mut off = Offline::default();
        off.add(decode(&encode(header("crag"), &named(&[&a, &b]))).unwrap());
        let crop = |seed, rect| Crop {
            features: Extracted::from_image(texture(480, 360, seed)).unwrap(),
            rect,
        };
        // Other rock first, then reference a's rock in the middle quarter.
        let crops = [
            crop(77, [0.0, 0.0, 0.5, 0.5]),
            crop(1, [0.25, 0.25, 0.5, 0.5]),
        ];
        let answer = off.identify_crops(&crops, Some(AT), Some(10.0));
        let index = Index {
            references: vec![a, b],
        };
        let p = Params::default();
        let direct = identify_crops(&index, &crops, Some(AT), &[], crate::identify::RADIUS_M, &p);
        let shaped = shape(&direct, crate::identify::RADIUS_M, &p);
        assert_eq!(answer.status, "match");
        assert_eq!(answer.climbs[0].line, shaped.climbs[0].line);
        assert_eq!(answer.climbs[0].grade.as_deref(), Some("5.8"));
        assert_eq!((answer.image.width, answer.image.height), (960, 720));
        let line = answer.climbs[0].line.as_ref().unwrap();
        assert!(line.points.iter().all(|q| (0.25..=0.75).contains(&q[0])));
        // Only other rock: no match, and no "not sure".
        let none = off.identify_crops(&crops[..1], Some(AT), Some(10.0));
        assert_eq!(none.status, "no_match");
        assert_eq!(none.suggestions, []);
    }

    #[test]
    fn nothing_near_says_no_coverage_and_why() {
        let a = reference("a", "wall-a", AT, 1);
        let mut off = Offline::default();
        off.add(decode(&encode(header("crag"), &named(&[&a]))).unwrap());
        let far = [44.0, -89.0];
        assert!(off.covers(AT) && !off.covers(far));
        let query = Extracted::from_image(texture(480, 360, 77)).unwrap();
        let answer = off.identify(&query, Some(far), Some(200.0));
        assert_eq!(answer.status, "no_coverage");
        assert_eq!(answer.retake, Some("poor_location"));
        assert_eq!(answer.climbs, []);
    }

    #[test]
    fn crags_are_added_replaced_and_removed() {
        let (a, b) = (
            reference("a", "wall-a", AT, 1),
            reference("b", "wall-b", AT, 2),
        );
        let mut off = Offline::default();
        off.add(decode(&encode(header("one"), &named(&[&a]))).unwrap());
        off.add(decode(&encode(header("two"), &named(&[&b]))).unwrap());
        assert_eq!(off.index.references.len(), 2);
        let mut newer = header("one");
        newer.version = "v2".to_string();
        off.add(decode(&encode(newer, &named(&[&a]))).unwrap());
        assert_eq!(off.index.references.len(), 2);
        assert_eq!(
            off.crags()
                .iter()
                .map(|h| (h.crag_uuid.as_str(), h.version.as_str()))
                .collect::<Vec<_>>(),
            [("two", "v1"), ("one", "v2")]
        );
        assert!(off.remove("one"));
        assert!(!off.remove("one"));
        assert_eq!(off.index.references.len(), 1);
        assert_eq!(off.index.references[0].id, "b");
        assert!(off.remove("two"));
        assert!(!off.covers(AT));
    }
}
