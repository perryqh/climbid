//! `XFeat` extraction for the browser (issue 144 spike).
//!
//! Built with `scripts/build_extract_wasm.sh`, which runs `wasm-bindgen` and puts
//! the module beside the timing page (`bench/index.html`). The model is inside the
//! module, so one file (about 3 MB plus code) is all a page needs to cache.
//!
//! Each extraction function returns the photo's features as
//! `climbid_engine_extract::wire` bytes: what a phone would upload instead of the
//! photo. [`offline`] identifies those features on the phone against downloaded
//! crags, with no server (issue 167).

pub mod face;
pub mod offline;

use wasm_bindgen::prelude::*;

/// Largest photo decoded, in pixels: the server's limit (`topo::photo::MAX_PIXELS`;
/// a test keeps them equal).
pub const MAX_PIXELS: u64 = 50_000_000;

pub(crate) fn js(e: &anyhow::Error) -> JsError {
    JsError::new(&format!("{e:#}"))
}

/// Features of a JPEG file's bytes, decoded and scaled in Rust exactly as the
/// server does with an upload today.
#[wasm_bindgen]
pub fn extract_photo(bytes: &[u8]) -> Result<Vec<u8>, JsError> {
    climbid_engine_extract::extract_photo(bytes, MAX_PIXELS).map_err(|e| js(&e))
}

/// Features of upright RGBA pixels from a canvas (`getImageData`), which the
/// browser has already decoded and oriented: skips the JPEG round trip.
#[wasm_bindgen]
pub fn extract_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, JsError> {
    climbid_engine_extract::extract_rgba(width, height, rgba).map_err(|e| js(&e))
}

/// Compiles the network for every input size, so the first photo doesn't wait.
#[wasm_bindgen]
pub fn warm_up() -> Result<(), JsError> {
    climbid_engine_extract::xfeat::warm_up().map_err(|e| js(&e))
}

/// Compiles the network for the one input size a `width` x `height` photo uses.
#[wasm_bindgen]
pub fn warm_up_for(width: u32, height: u32) -> Result<(), JsError> {
    climbid_engine_extract::xfeat::warm_up_for(width, height).map_err(|e| js(&e))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_up_to_the_servers_limit() {
        assert_eq!(super::MAX_PIXELS, climbid_engine_topo::photo::MAX_PIXELS);
    }
}
