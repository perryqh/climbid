//! `XFeat` feature extraction, and nothing the browser can't run.
//!
//! The server's matcher (`climbid-engine-matcher`) uses this for every photo. The
//! same code compiles to `wasm32-unknown-unknown` (`crates/extract-wasm`) so a phone
//! can extract features itself and upload them instead of the photo (issue 144).
//! So this crate has no tokio, database, filesystem or threads.
//!
//! - [`photo`]: decode a JPEG upright at the working size.
//! - [`xfeat`]: the network (tract) and everything after it: NMS, top-k, descriptors.
//! - [`quant`]: one descriptor as 64 `i8` values and a scale, as the matcher stores it.
//! - [`wire`]: a photo's features as compact bytes, for upload.

pub mod photo;
pub mod quant;
pub mod wire;
pub mod xfeat;

pub use photo::WORK_SIZE;

use anyhow::Result;
use image::DynamicImage;

/// Features of a working-size image (see [`photo::to_work_size`]), as [`wire`] bytes.
pub fn extract_image(image: &DynamicImage) -> Result<Vec<u8>> {
    let input = xfeat::gray_input(image);
    let (cw, ch) = (input.content_w, input.content_h);
    let features = xfeat::detect(input)?;
    wire::encode(image.width(), image.height(), cw, ch, &features)
}

/// Features of a photo file held in memory (JPEG), as [`wire`] bytes: what the
/// server does with an upload today, end to end.
pub fn extract_photo(bytes: &[u8], max_pixels: u64) -> Result<Vec<u8>> {
    extract_image(&photo::upright_from_bytes(bytes, max_pixels)?)
}

/// Features of upright RGBA pixels (a browser canvas's `getImageData`), scaled to
/// the working size first. Skips the JPEG round trip the upload makes today.
pub fn extract_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>> {
    let img = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| {
        anyhow::anyhow!(
            "{width} x {height} RGBA needs {} bytes",
            u64::from(width) * u64::from(height) * 4
        )
    })?;
    extract_image(&photo::to_work_size(DynamicImage::ImageRgba8(img)))
}
