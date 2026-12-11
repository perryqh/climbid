//! Decoding a photo upright at the working size, with a guard against huge headers.

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, imageops::FilterType};
use std::io::{BufRead, Cursor, Seek};

/// Long side of the working image in pixels.
pub const WORK_SIZE: u32 = 1600;

/// Refuses a `width` x `height` photo over `max_pixels`.
pub fn check_pixels(width: u32, height: u32, max_pixels: u64) -> Result<()> {
    ensure!(
        u64::from(width) * u64::from(height) <= max_pixels,
        "the photo is {width} x {height}, over the {} megapixel limit",
        max_pixels / 1_000_000
    );
    Ok(())
}

/// A photo held in memory, upright (EXIF orientation applied) and scaled so its
/// long side is at most [`WORK_SIZE`]. Refuses one over `max_pixels`.
pub fn upright_from_bytes(bytes: &[u8], max_pixels: u64) -> Result<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    upright_from_reader(reader, max_pixels).context("decoding photo")
}

/// As [`upright_from_bytes`], from any reader (the matcher passes files).
pub fn upright_from_reader<R: BufRead + Seek>(
    mut reader: ImageReader<R>,
    max_pixels: u64,
) -> Result<DynamicImage> {
    // No single allocation over a `max_pixels` RGBA buffer. The `image` crate's
    // default is 512 MiB per allocation, which a few concurrent requests on a small
    // server could still turn into an out-of-memory kill.
    let mut limits = Limits::default();
    limits.max_alloc = Some(max_pixels * 4);
    reader.limits(limits);
    let mut dec = reader.into_decoder()?;
    // The header's claimed size, checked before any pixels are decoded.
    let (w, h) = dec.dimensions();
    check_pixels(w, h, max_pixels)?;
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    Ok(to_work_size(img))
}

/// Scales `img` down so its long side is [`WORK_SIZE`]; smaller images stay as they are.
pub fn to_work_size(img: DynamicImage) -> DynamicImage {
    let long = img.width().max(img.height());
    if long <= WORK_SIZE {
        return img;
    }
    let s = WORK_SIZE as f32 / long as f32;
    img.resize_exact(
        (img.width() as f32 * s).round() as u32,
        (img.height() as f32 * s).round() as u32,
        FilterType::Triangle,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    #[test]
    fn decodes_and_scales_to_the_working_size() {
        let img = upright_from_bytes(&jpeg(64, 48), 50_000_000).unwrap();
        assert_eq!((img.width(), img.height()), (64, 48));
        let img = upright_from_bytes(&jpeg(3200, 2400), 50_000_000).unwrap();
        assert_eq!((img.width(), img.height()), (1600, 1200));
        let img = upright_from_bytes(&jpeg(1000, 2000), 50_000_000).unwrap();
        assert_eq!((img.width(), img.height()), (800, 1600));
    }

    #[test]
    fn refuses_a_photo_over_the_limit_before_decoding() {
        let e = format!(
            "{:#}",
            upright_from_bytes(&jpeg(400, 300), 100_000).unwrap_err()
        );
        assert!(
            e.contains("400 x 300") && e.contains("megapixel limit"),
            "{e}"
        );
        check_pixels(8_000, 6_250, 50_000_000).unwrap();
        assert!(check_pixels(8_000, 6_251, 50_000_000).is_err());
        assert!(check_pixels(u32::MAX, u32::MAX, 50_000_000).is_err());
    }

    #[test]
    fn refuses_bytes_that_are_not_a_photo() {
        assert!(upright_from_bytes(b"not a jpeg", 50_000_000).is_err());
        assert!(upright_from_bytes(&[], 50_000_000).is_err());
    }
}
