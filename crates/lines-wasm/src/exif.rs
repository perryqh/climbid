//! What a photo's EXIF says (issue 185).

use wasm_bindgen::prelude::*;

/// What a photo's EXIF says (`climbid_engine_topo::exif::read`, issue 185), the
/// reader the server uses: JSON `{"orientation", "gps": [lat, lng] | null,
/// "taken_at": {year, month, day, hour, minute, second, millis,
/// offset_minutes} | null}`. Give it the start of the file; EXIF sits in the
/// first 64 KB of a JPEG.
#[wasm_bindgen]
#[must_use]
pub fn exif(bytes: &[u8]) -> String {
    serde_json::to_string(&climbid_engine_topo::exif::read(bytes)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::exif;

    #[test]
    fn exif_of_a_photo_without_any() {
        let v: serde_json::Value = serde_json::from_str(&exif(b"plain bytes")).unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "orientation": 1, "gps": null, "taken_at": null })
        );
    }
}
