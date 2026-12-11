//! Field Mode's check of a new angle against a face's key photo, on the phone
//! (docs/faces.md): the page reads both photos' features, then asks here
//! whether the key's lines will carry onto the angle.

use climbid_engine_matcher::face_check::check;
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_matcher::transfer::Params;
use wasm_bindgen::prelude::*;

/// Checks an angle against its face's key photo. `key` and `angle` are XFD1
/// feature bytes; `starts` is a JSON list of `[x, y]` start taps on the key, as
/// fractions (`[]` for none). Answers [`climbid_engine_matcher::face_check::FaceCheck`]
/// as JSON.
pub fn face_check_json(key: &[u8], angle: &[u8], starts: &str) -> anyhow::Result<String> {
    let read = |b: &[u8]| -> anyhow::Result<Extracted> {
        Ok(Extracted::from_wire(climbid_engine_extract::wire::decode(
            b,
        )?))
    };
    let starts: Vec<[f64; 2]> = serde_json::from_str(starts)?;
    anyhow::ensure!(starts.len() <= 200, "at most 200 start taps");
    let c = check(&read(key)?, &read(angle)?, &starts, &Params::default());
    Ok(serde_json::to_string(&c)?)
}

/// See [`face_check_json`].
#[wasm_bindgen]
pub fn face_check(key: &[u8], angle: &[u8], starts: &str) -> Result<String, JsError> {
    face_check_json(key, angle, starts).map_err(|e| crate::js(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use climbid_engine_matcher::testing::texture;

    fn wire(seed: u64) -> Vec<u8> {
        let rgba = texture(640, 480, seed).to_rgba8();
        climbid_engine_extract::extract_rgba(640, 480, rgba.into_raw()).unwrap()
    }

    #[test]
    fn answers_the_verdict_as_json_and_refuses_bad_input() {
        let (k, other) = (wire(7), wire(99));
        let same: serde_json::Value =
            serde_json::from_str(&face_check_json(&k, &k, "[[0.5, 0.5]]").unwrap()).unwrap();
        assert_eq!(same["verdict"], "same_as_key", "{same}");
        assert_eq!(same["starts"].as_array().unwrap().len(), 1);
        let diff: serde_json::Value =
            serde_json::from_str(&face_check_json(&k, &other, "[]").unwrap()).unwrap();
        assert_eq!(diff["verdict"], "different_face", "{diff}");
        assert!(face_check_json(b"nope", &k, "[]").is_err());
        assert!(face_check_json(&k, &k, "not json").is_err());
    }
}
