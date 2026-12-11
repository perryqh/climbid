//! Facts read from a photo file: upright size, hash, capture GPS.

#[cfg(feature = "native")]
use anyhow::{Context, Result, ensure};
#[cfg(feature = "native")]
use sha2::{Digest, Sha256};
#[cfg(feature = "native")]
use std::path::Path;

/// Largest photo the engine will decode, in pixels (50 megapixels). Phone cameras
/// save 12 to 50 MP. A JPEG header can claim a canvas far bigger than its file, so
/// photos are checked against this before any pixel buffer is allocated.
pub const MAX_PIXELS: u64 = 50_000_000;

/// Refuses a `width` x `height` photo over [`MAX_PIXELS`].
#[cfg(feature = "native")]
pub fn check_pixels(width: u32, height: u32) -> Result<()> {
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "the photo is {width} x {height}, over the {} megapixel limit",
        MAX_PIXELS / 1_000_000
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct PhotoFacts {
    /// Size as stored in the file.
    pub raw_width: u32,
    pub raw_height: u32,
    /// EXIF orientation, 1 when absent.
    pub orientation: u16,
    /// Size as shown upright (width and height swapped for orientations 5 to 8).
    pub width: u32,
    pub height: u32,
    /// Hex SHA-256 of the file bytes.
    pub sha256: String,
    /// `[lat, lng]` from EXIF GPS, rounded to 5 decimals (about 1 m).
    pub gps: Option<[f64; 2]>,
}

#[cfg(feature = "native")]
impl PhotoFacts {
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_bytes(&bytes)
            .with_context(|| format!("reading image facts from {}", path.display()))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let size = imagesize::blob_size(bytes).context("not an image imagesize understands")?;
        let (raw_width, raw_height) = (size.width as u32, size.height as u32);
        let exif = exif::Reader::new()
            .read_from_container(&mut std::io::Cursor::new(bytes))
            .ok();
        let orientation = exif
            .as_ref()
            .and_then(|e| e.get_field(exif::Tag::Orientation, exif::In::PRIMARY))
            .and_then(|f| f.value.get_uint(0))
            .map(|v| v as u16)
            .filter(|v| (1..=8).contains(v))
            .unwrap_or(1);
        let (width, height) = if orientation >= 5 {
            (raw_height, raw_width)
        } else {
            (raw_width, raw_height)
        };
        let gps = exif.as_ref().and_then(gps_from_exif);
        let sha256 = hex(&Sha256::digest(bytes));
        Ok(Self {
            raw_width,
            raw_height,
            orientation,
            width,
            height,
            sha256,
            gps,
        })
    }
}

#[cfg(feature = "native")]
fn gps_from_exif(e: &exif::Exif) -> Option<[f64; 2]> {
    let coord = |tag, reference, negative: &[u8]| -> Option<f64> {
        let field = e.get_field(tag, exif::In::PRIMARY)?;
        let exif::Value::Rational(parts) = &field.value else {
            return None;
        };
        if parts.len() < 3 {
            return None;
        }
        let deg = parts[0].to_f64() + parts[1].to_f64() / 60.0 + parts[2].to_f64() / 3600.0;
        let sign = match e.get_field(reference, exif::In::PRIMARY).map(|f| &f.value) {
            Some(exif::Value::Ascii(v)) if v.first().is_some_and(|s| s.as_slice() == negative) => {
                -1.0
            }
            _ => 1.0,
        };
        Some(sign * deg)
    };
    let lat = coord(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef, b"S")?;
    let lng = coord(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef, b"W")?;
    let r = |v: f64| (v * 1e5).round() / 1e5;
    Some([r(lat), r(lng)])
}

/// Lower-case hex of `bytes`, two digits a byte.
#[cfg(feature = "native")]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // Writing to a String cannot fail.
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Test helper: a small JPEG, optionally with an EXIF orientation tag.
#[cfg(all(any(test, feature = "testing"), feature = "native"))]
#[doc(hidden)]
pub mod testing {
    /// Returns JPEG bytes of a `w` x `h` image. With `orientation`, an EXIF
    /// APP1 segment carrying that orientation is inserted after SOI.
    pub fn jpeg(w: u32, h: u32, orientation: Option<u16>) -> Vec<u8> {
        let mut plain = Vec::new();
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([120, 110, 100]));
        image::DynamicImage::ImageRgb8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut plain),
                image::ImageFormat::Jpeg,
            )
            .expect("encode jpeg");
        let Some(o) = orientation else { return plain };
        with_orientation(&plain, o)
    }

    /// Rewrites the frame header (SOF0/SOF2) of `jpeg` to claim `w` x `h`, leaving the
    /// scan data alone: a small file whose header asks for a huge canvas.
    pub fn claim_size(jpeg: &[u8], w: u16, h: u16) -> Vec<u8> {
        let mut out = jpeg.to_vec();
        let mut i = 2;
        while i + 9 < out.len() {
            assert_eq!(out[i], 0xFF, "not at a JPEG marker");
            let marker = out[i + 1];
            let len = u16::from_be_bytes([out[i + 2], out[i + 3]]) as usize;
            if marker == 0xC0 || marker == 0xC2 {
                out[i + 5..i + 7].copy_from_slice(&h.to_be_bytes());
                out[i + 7..i + 9].copy_from_slice(&w.to_be_bytes());
                return out;
            }
            i += 2 + len;
        }
        panic!("no SOF0/SOF2 frame header");
    }

    /// Inserts an EXIF APP1 segment carrying orientation `o` after SOI.
    pub fn with_orientation(plain: &[u8], o: u16) -> Vec<u8> {
        // TIFF, big endian: header, IFD0 with one entry (Orientation, SHORT, 1), next IFD = 0.
        let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
        tiff.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        tiff.extend_from_slice(&o.to_be_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let len = (app1.len() + 2) as u16;
        let mut out = plain[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&app1);
        out.extend_from_slice(&plain[2..]);
        out
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[test]
    fn hex_is_two_lowercase_digits_a_byte() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        // Same digest text as before (the SHA-256 of "abc").
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn check_pixels_allows_up_to_the_limit() {
        check_pixels(8_000, 6_250).unwrap(); // exactly 50 MP
        check_pixels(0, 0).unwrap();
        let e = check_pixels(8_000, 6_251).unwrap_err().to_string();
        assert!(
            e.contains("8000 x 6251") && e.contains("50 megapixel"),
            "{e}"
        );
        // No u32 overflow on the product.
        assert!(check_pixels(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn claim_size_rewrites_the_header_only() {
        let small = testing::jpeg(40, 30, None);
        let big = testing::claim_size(&small, 20_000, 30_000);
        assert_eq!(big.len(), small.len());
        let f = PhotoFacts::from_bytes(&big).unwrap();
        assert_eq!((f.raw_width, f.raw_height), (20_000, 30_000));
    }

    #[test]
    fn plain_jpeg_is_upright() {
        let f = PhotoFacts::from_bytes(&testing::jpeg(40, 30, None)).unwrap();
        assert_eq!((f.width, f.height, f.orientation), (40, 30, 1));
        assert_eq!(f.sha256.len(), 64);
        assert_eq!(f.gps, None);
    }

    #[test]
    fn orientation_6_swaps_width_and_height() {
        // The Pixel stores East Rampart photos sideways like this (4080 x 3064, orientation 6).
        let f = PhotoFacts::from_bytes(&testing::jpeg(40, 30, Some(6))).unwrap();
        assert_eq!((f.raw_width, f.raw_height), (40, 30));
        assert_eq!((f.width, f.height, f.orientation), (30, 40, 6));
    }

    #[test]
    fn orientation_3_keeps_size() {
        let f = PhotoFacts::from_bytes(&testing::jpeg(40, 30, Some(3))).unwrap();
        assert_eq!((f.width, f.height), (40, 30));
    }
}
