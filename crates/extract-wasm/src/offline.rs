//! Offline identify for the browser (issue 167): the crags a phone downloaded,
//! held in this module's memory, and identify run against them.
//!
//! The page (its worker) loads each crag's bundle from storage once per visit
//! with [`offline_add`], then passes each photo's features (the same XFD1 bytes
//! [`crate::extract_rgba`] gives) to [`offline_identify`], which answers with
//! the server's identify answer as JSON. Everything runs on this one thread.

use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::offline::{Offline, decode};
use serde::Serialize;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;

thread_local! {
    static HELD: RefCell<Offline> = RefCell::new(Offline::default());
}

/// A crag as the page lists it.
#[derive(Serialize)]
struct Held<'a> {
    crag_uuid: &'a str,
    crag_name: &'a str,
    version: &'a str,
    built_at: &'a str,
    references: usize,
}

fn held_json(off: &Offline) -> String {
    let crags: Vec<Held> = off
        .crags()
        .iter()
        .map(|h| Held {
            crag_uuid: &h.crag_uuid,
            crag_name: &h.crag_name,
            version: &h.version,
            built_at: &h.built_at,
            references: h.references.len(),
        })
        .collect();
    serde_json::to_string(&crags).expect("serializes")
}

/// Adds a bundle (replacing an older copy of its crag). Returns every crag held.
pub fn add(bytes: &[u8]) -> anyhow::Result<String> {
    let bundle = decode(bytes)?;
    Ok(HELD.with_borrow_mut(|off| {
        off.add(bundle);
        held_json(off)
    }))
}

/// Identifies features (XFD1 bytes) against the crags held, as JSON.
pub fn identify(
    features: &[u8],
    gps: Option<[f64; 2]>,
    accuracy_m: Option<f64>,
) -> anyhow::Result<String> {
    let query = Extracted::from_wire(climbid_engine_extract::wire::decode(features)?);
    HELD.with_borrow(|off| {
        anyhow::ensure!(!off.crags().is_empty(), "no crags downloaded");
        Ok(serde_json::to_string(
            &off.identify(&query, gps, accuracy_m),
        )?)
    })
}

/// Looks closer: identifies crops of the photo (their XFD1 bytes one after
/// another, `lengths` long, with `rects` as x, y, w, h per crop) against the
/// crags held, as JSON.
pub fn identify_crops(
    features: &[u8],
    lengths: &[u32],
    rects: &[f64],
    gps: Option<[f64; 2]>,
    accuracy_m: Option<f64>,
) -> anyhow::Result<String> {
    use climbid_engine_matcher::identify::{Crop, MAX_CROPS};
    anyhow::ensure!(
        !lengths.is_empty() && lengths.len() <= MAX_CROPS && rects.len() == lengths.len() * 4,
        "send 1 to {MAX_CROPS} crops, each with x, y, w, h"
    );
    let mut at = 0usize;
    let mut crops = Vec::with_capacity(lengths.len());
    for (&len, r) in lengths.iter().zip(rects.as_chunks::<4>().0) {
        let end = at
            .checked_add(len as usize)
            .filter(|&e| e <= features.len())
            .ok_or_else(|| anyhow::anyhow!("crop lengths run past the features"))?;
        let rect = *r;
        anyhow::ensure!(Crop::valid_rect(rect), "a crop must lie inside the photo");
        crops.push(Crop {
            features: Extracted::from_wire(climbid_engine_extract::wire::decode(
                &features[at..end],
            )?),
            rect,
        });
        at = end;
    }
    anyhow::ensure!(at == features.len(), "bytes after the last crop");
    HELD.with_borrow(|off| {
        anyhow::ensure!(!off.crags().is_empty(), "no crags downloaded");
        Ok(serde_json::to_string(
            &off.identify_crops(&crops, gps, accuracy_m),
        )?)
    })
}

fn gps(lat: Option<f64>, lng: Option<f64>) -> Option<[f64; 2]> {
    lat.zip(lng)
        .filter(|(a, b)| a.is_finite() && b.is_finite())
        .map(|(a, b)| [a, b])
}

/// Adds a crag's bundle, as downloaded from `/web/offline/crags/{uuid}`.
/// Returns every crag held, as JSON.
#[wasm_bindgen]
pub fn offline_add(bytes: &[u8]) -> Result<String, JsError> {
    add(bytes).map_err(|e| crate::js(&e))
}

/// Drops a crag. Returns whether it was held.
#[wasm_bindgen]
pub fn offline_remove(crag_uuid: &str) -> bool {
    HELD.with_borrow_mut(|off| off.remove(crag_uuid))
}

/// Every crag held, as JSON: uuid, name, version, build time, reference count.
#[wasm_bindgen]
pub fn offline_crags() -> String {
    HELD.with_borrow(held_json)
}

/// Whether a reference held lies within reach of this fix, so identify can
/// answer here without the server.
#[wasm_bindgen]
pub fn offline_covers(lat: f64, lng: f64) -> bool {
    gps(Some(lat), Some(lng)).is_some_and(|g| HELD.with_borrow(|off| off.covers(g)))
}

/// Identifies a photo from its features against the crags held, and answers as
/// the server's identify would, as JSON (with `on_phone: true`).
#[wasm_bindgen]
pub fn offline_identify(
    features: &[u8],
    lat: Option<f64>,
    lng: Option<f64>,
    accuracy_m: Option<f64>,
) -> Result<String, JsError> {
    identify(
        features,
        gps(lat, lng),
        accuracy_m.filter(|a| a.is_finite()),
    )
    .map_err(|e| crate::js(&e))
}

/// Looks closer at a photo that matched nothing: identifies up to four crops
/// of it, read at full resolution, and answers as the server's crops request
/// would, as JSON. `features` holds each crop's XFD1 bytes in turn, `lengths`
/// long; `rects` is x, y, w, h (fractions of the photo) per crop.
#[wasm_bindgen]
pub fn offline_identify_crops(
    features: &[u8],
    lengths: &[u32],
    rects: &[f64],
    lat: Option<f64>,
    lng: Option<f64>,
    accuracy_m: Option<f64>,
) -> Result<String, JsError> {
    identify_crops(
        features,
        lengths,
        rects,
        gps(lat, lng),
        accuracy_m.filter(|a| a.is_finite()),
    )
    .map_err(|e| crate::js(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_matcher::identify::Reference;
    use climbid_engine_matcher::offline::{FORMAT, Header, encode};
    use climbid_engine_matcher::testing::texture;
    use climbid_engine_matcher::transfer::Params;
    use std::collections::BTreeMap;

    const AT: [f64; 2] = [43.42, -89.72];

    fn bundle(crag: &str, seed: u64) -> Vec<u8> {
        let img = texture(480, 360, seed);
        let reference = Reference {
            id: format!("{crag}/0000"),
            sidecar: serde_json::from_value(serde_json::json!({
                "schema": "climbid-engine/topo@1",
                "photo": {"id": "x", "width": 480, "height": 360, "gps": AT, "area_uuid": "wall"},
                "lines": [{"climb_uuid": "climb", "climb_name": "Climb", "points": [[0.3, 0.9], [0.4, 0.1]]}],
                "updated_at": "2026-12-11T00:00:00Z"
            }))
            .unwrap(),
            features: Extracted::from_image(img).unwrap(),
            scaled: vec![],
        };
        let header = Header {
            format: FORMAT.into(),
            crag_uuid: crag.into(),
            crag_name: format!("Crag {crag}"),
            version: "v1".into(),
            built_at: "2026-12-11T00:00:00Z".into(),
            radius_m: 150.0,
            params: Params::default(),
            references: vec![],
            areas: BTreeMap::new(),
            climbs: BTreeMap::new(),
        };
        encode(header, &[(reference.id.clone(), &reference)])
    }

    // One test, since the crags held are this thread's.
    #[test]
    fn crags_are_held_and_photos_identified_against_them() {
        let features = climbid_engine_extract::extract_image(&texture(480, 360, 3)).unwrap();
        let e = identify(&features, Some(AT), None).unwrap_err();
        assert!(e.to_string().contains("no crags"), "{e}");
        assert_eq!(offline_crags(), "[]");
        assert!(!offline_covers(AT[0], AT[1]));

        let held: serde_json::Value =
            serde_json::from_str(&add(&bundle("one", 3)).unwrap()).unwrap();
        assert_eq!(held[0]["crag_uuid"], "one");
        assert_eq!(held[0]["references"], 1);
        add(&bundle("two", 4)).unwrap();
        assert!(offline_covers(AT[0], AT[1]));
        assert!(!offline_covers(44.0, -89.0));
        assert!(!offline_covers(f64::NAN, AT[1]));

        let answer: serde_json::Value =
            serde_json::from_str(&identify(&features, Some(AT), Some(8.0)).unwrap()).unwrap();
        assert_eq!(answer["status"], "match", "{answer}");
        assert_eq!(answer["on_phone"], true);
        assert_eq!(answer["climbs"][0]["climb_uuid"], "climb");
        assert_eq!(gps(Some(f64::INFINITY), Some(1.0)), None);
        assert_eq!(gps(Some(1.0), None), None);

        // Looking closer: the crag's rock in the photo's middle quarter.
        let other = climbid_engine_extract::extract_image(&texture(480, 360, 77)).unwrap();
        let both = [other.as_slice(), features.as_slice()].concat();
        let lengths = [other.len() as u32, features.len() as u32];
        let rects = [0.0, 0.0, 0.5, 0.5, 0.25, 0.25, 0.5, 0.5];
        let answer: serde_json::Value =
            serde_json::from_str(&identify_crops(&both, &lengths, &rects, Some(AT), None).unwrap())
                .unwrap();
        assert_eq!(answer["status"], "match", "{answer}");
        assert_eq!(answer["image"]["width"], 960);
        let x = answer["climbs"][0]["line"]["points"][0][0]
            .as_f64()
            .unwrap();
        assert!((0.25..=0.75).contains(&x), "{answer}");
        for (l, r) in [
            (&lengths[..1], &rects[..]),
            (&[], &[][..]),
            (&[both.len() as u32 + 1], &rects[..4]),
            (&lengths[..1], &[0.6, 0.0, 0.5, 0.5][..]),
        ] {
            assert!(identify_crops(&both, l, r, Some(AT), None).is_err());
        }
        assert!(identify_crops(&both, &lengths[..1], &rects[..4], Some(AT), None).is_err());

        assert!(add(b"not a bundle").is_err());
        assert!(identify(b"not features", Some(AT), None).is_err());

        assert!(offline_remove("one"));
        assert!(!offline_remove("one"));
        let held: serde_json::Value = serde_json::from_str(&offline_crags()).unwrap();
        assert_eq!(held.as_array().unwrap().len(), 1);
        assert_eq!(held[0]["crag_uuid"], "two");
        assert!(offline_remove("two"));
    }
}
