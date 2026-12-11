//! Photos, multipart forms and the identify contract, for tests.

use climbid_engine_matcher::identify::Reference;
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::testing::texture;
use climbid_engine_topo::format::{Line, Sidecar};

pub const AT: [f64; 2] = [43.4136, -89.7124];

pub fn jpeg(seed: u64) -> Vec<u8> {
    let mut out = Vec::new();
    texture(480, 640, seed)
        .write_to(
            &mut std::io::Cursor::new(&mut out),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    out
}

pub fn reference(id: &str, seed: u64, area: Option<&str>) -> Reference {
    let mut sidecar: Sidecar = serde_json::from_value(serde_json::json!({
        "schema": "climbid-engine/topo@1",
        "photo": {"id": id, "width": 480, "height": 640, "gps": AT, "area_uuid": area},
        "lines": [],
        "updated_at": "2026-12-03T00:00:00Z"
    }))
    .unwrap();
    for (name, x, hidden) in [("Left Crack", 0.3, false), ("Right Face", 0.6, true)] {
        let mut l: Line = serde_json::from_value(serde_json::json!({
            "climb_uuid": format!("local:{}", name.to_lowercase().replace(' ', "-")),
            "climb_name": name,
            "points": [[x, 0.9], [x + 0.05, 0.5], [x + 0.1, 0.1]]
        }))
        .unwrap();
        if hidden {
            l.hidden = vec![[1, 2]];
        }
        sidecar.lines.push(l);
    }
    // Decode the JPEG, as a real reference would be, so the query matches it closely.
    let features = Extracted::from_bytes(&jpeg(seed)).unwrap();
    Reference {
        id: id.into(),
        sidecar,
        features,
        scaled: vec![],
    }
}

impl<'a> Part<'a> {
    /// Features of a zoomed-in crop of the photo ("look closer").
    pub fn crop(bytes: &'a [u8]) -> Self {
        Self {
            name: "crop",
            content_type: "application/octet-stream",
            bytes,
        }
    }
}

/// A multipart body with the given text fields and, if any, the photo.
pub fn form(photo: Option<&[u8]>, fields: &[(&str, &str)]) -> (String, Vec<u8>) {
    let parts: Vec<Part> = photo.map(Part::photo).into_iter().collect();
    form_with(&parts, fields)
}

/// A file part of a multipart body.
pub struct Part<'a> {
    pub name: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

impl<'a> Part<'a> {
    pub fn photo(bytes: &'a [u8]) -> Self {
        Self {
            name: "photo",
            content_type: "image/jpeg",
            bytes,
        }
    }

    /// Features the phone extracted (`XFD1` bytes), sent instead of the photo.
    pub fn features(bytes: &'a [u8]) -> Self {
        Self {
            name: "features",
            content_type: "application/octet-stream",
            bytes,
        }
    }
}

/// A multipart body with the given text fields, then the file parts.
pub fn form_with(parts: &[Part], fields: &[(&str, &str)]) -> (String, Vec<u8>) {
    let b = "XBOUNDARYX";
    let mut body = Vec::new();
    for (k, v) in fields {
        body.extend(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    for p in parts {
        body.extend(
            format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"p\"\r\nContent-Type: {}\r\n\r\n",
                p.name, p.content_type
            )
            .as_bytes(),
        );
        body.extend(p.bytes);
        body.extend(b"\r\n");
    }
    body.extend(format!("--{b}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={b}"), body)
}

/// The features a phone would extract from [`jpeg`]`(seed)`, as `XFD1` bytes:
/// the same extraction the browser build runs.
pub fn features(seed: u64) -> Vec<u8> {
    climbid_engine_extract::extract_photo(&jpeg(seed), 100_000_000).unwrap()
}

/// SHA-256 of `bytes`, as the 64 hex digits a `photo_sha256` field carries.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    sha2::Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The pinned contract, with `$ref` pointing at one of its schemas.
fn validator(schema: &str) -> jsonschema::Validator {
    let text = include_str!("../../../../contracts/identify-v1.yaml");
    let mut doc: serde_json::Value = serde_norway::from_str(text).unwrap();
    doc["$ref"] = format!("#/components/schemas/{schema}").into();
    jsonschema::draft202012::new(&doc).unwrap()
}

pub fn assert_fits(schema: &str, v: &serde_json::Value) {
    let errs: Vec<String> = validator(schema)
        .iter_errors(v)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect();
    assert!(
        errs.is_empty(),
        "{schema} contract violations: {errs:?}\n{v:#}"
    );
}

pub fn near() -> Vec<(&'static str, String)> {
    vec![
        ("lat", AT[0].to_string()),
        ("lng", (AT[1] - 0.0001).to_string()),
    ]
}

pub fn fields<'a>(v: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    v.iter().map(|(k, s)| (*k, s.as_str())).collect()
}
