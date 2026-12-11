//! What a photo's EXIF says: orientation, where it was taken, when.
//!
//! The one EXIF reader: the server reads photo files with it ([`crate::photo`])
//! and the browser runs it on a library photo before sending it (issue 185),
//! through the route-line module. It needs no files, so it builds for wasm32.

use serde::Serialize;

/// When EXIF says a photo was taken: the camera's clock as it read, plus the
/// UTC offset when the camera saved one (`OffsetTimeOriginal`, EXIF 2.31).
/// Without an offset the time is local to wherever the photo was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TakenAt {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// Milliseconds, from `SubSecTimeOriginal`; 0 when absent.
    pub millis: u16,
    /// Minutes east of UTC, from `OffsetTimeOriginal`.
    pub offset_minutes: Option<i16>,
}

/// The facts the engine uses from a photo's EXIF.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ExifFacts {
    /// EXIF orientation 1 to 8, 1 when absent or out of range.
    pub orientation: u16,
    /// `[lat, lng]` rounded to 5 decimals (about 1 m). None when absent, at
    /// exactly 0, 0 (a camera with no fix) or out of range.
    pub gps: Option<[f64; 2]>,
    /// `DateTimeOriginal`, when the shutter fired.
    pub taken_at: Option<TakenAt>,
}

impl Default for ExifFacts {
    fn default() -> Self {
        Self {
            orientation: 1,
            gps: None,
            taken_at: None,
        }
    }
}

/// Reads EXIF from a JPEG (or another container kamadak-exif knows). A photo
/// without EXIF, or with EXIF it can't parse, gives the defaults.
#[must_use]
pub fn read(bytes: &[u8]) -> ExifFacts {
    let Ok(e) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes)) else {
        return ExifFacts::default();
    };
    let orientation = e
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| (1..=8).contains(v))
        .unwrap_or(1);
    ExifFacts {
        orientation,
        gps: gps(&e),
        taken_at: taken_at(&e),
    }
}

fn gps(e: &exif::Exif) -> Option<[f64; 2]> {
    let coord = |tag, reference, negative: &[u8]| -> Option<f64> {
        let field = e.get_field(tag, exif::In::PRIMARY)?;
        let exif::Value::Rational(parts) = &field.value else {
            return None;
        };
        if parts.len() < 3 || parts.iter().take(3).any(|p| p.denom == 0) {
            return None;
        }
        let deg = parts[0].to_f64() + parts[1].to_f64() / 60.0 + parts[2].to_f64() / 3600.0;
        let sign = match e.get_field(reference, exif::In::PRIMARY).map(|f| &f.value) {
            Some(exif::Value::Ascii(v)) if v.first().is_some_and(|s| s.starts_with(negative)) => {
                -1.0
            }
            _ => 1.0,
        };
        Some(sign * deg)
    };
    let lat = coord(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef, b"S")?;
    let lng = coord(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef, b"W")?;
    if (lat == 0.0 && lng == 0.0) || lat.abs() > 90.0 || lng.abs() > 180.0 {
        return None;
    }
    let r = |v: f64| (v * 1e5).round() / 1e5;
    Some([r(lat), r(lng)])
}

fn ascii(e: &exif::Exif, tag: exif::Tag) -> Option<&str> {
    match &e.get_field(tag, exif::In::PRIMARY)?.value {
        exif::Value::Ascii(v) => std::str::from_utf8(v.first()?).ok().map(str::trim),
        _ => None,
    }
}

fn taken_at(e: &exif::Exif) -> Option<TakenAt> {
    let mut t = parse_date_time(ascii(e, exif::Tag::DateTimeOriginal)?)?;
    t.millis = ascii(e, exif::Tag::SubSecTimeOriginal).map_or(0, parse_sub_sec);
    t.offset_minutes = ascii(e, exif::Tag::OffsetTimeOriginal).and_then(parse_offset);
    Some(t)
}

/// `YYYY:MM:DD HH:MM:SS`, as EXIF writes it. Blank or zeroed dates (cameras
/// with no clock set write `0000:00:00 00:00:00` or spaces) give None.
fn parse_date_time(s: &str) -> Option<TakenAt> {
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b':'
        || b[7] != b':'
        || b[10] != b' '
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<u16> {
        let part = s.get(from..to)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let small = |from, to, max: u8| -> Option<u8> {
        u8::try_from(num(from, to)?).ok().filter(|v| *v <= max)
    };
    let t = TakenAt {
        year: num(0, 4).filter(|y| (1900..=9999).contains(y))?,
        month: small(5, 7, 12).filter(|m| *m >= 1)?,
        day: small(8, 10, 31).filter(|d| *d >= 1)?,
        hour: small(11, 13, 23)?,
        minute: small(14, 16, 59)?,
        // 60 for a leap second.
        second: small(17, 19, 60)?,
        millis: 0,
        offset_minutes: None,
    };
    Some(t)
}

/// `SubSecTimeOriginal`: digits of a fraction of a second ("5" is 500 ms).
fn parse_sub_sec(s: &str) -> u16 {
    let digits: String = s.chars().take_while(char::is_ascii_digit).take(3).collect();
    if digits.is_empty() {
        return 0;
    }
    let scale = 10u16.pow(3 - u32::try_from(digits.len()).unwrap_or(3));
    digits.parse::<u16>().map_or(0, |v| v * scale)
}

/// `OffsetTimeOriginal`: `+HH:MM` or `-HH:MM`.
fn parse_offset(s: &str) -> Option<i16> {
    let b = s.as_bytes();
    if b.len() != 6 || b[3] != b':' {
        return None;
    }
    let sign = match b[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let h: i16 = s.get(1..3)?.parse().ok()?;
    let m: i16 = s.get(4..6)?.parse().ok()?;
    if !(0..=14).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    Some(sign * (h * 60 + m))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG holding only an APP1 EXIF segment with `entries` in IFD0, the GPS
    /// IFD and the Exif IFD (each `(tag, type, count, data)`, big-endian), then
    /// the end-of-image marker. kamadak-exif needs no image data.
    fn jpeg(ifd0: &[Entry], gps: &[Entry], exif_ifd: &[Entry]) -> Vec<u8> {
        let mut ifd0 = ifd0.to_vec();
        if !gps.is_empty() {
            ifd0.push(Entry::long(0x8825, 0)); // patched below
        }
        if !exif_ifd.is_empty() {
            ifd0.push(Entry::long(0x8769, 0));
        }
        ifd0.sort_by_key(|e| e.tag);
        let mut tiff = b"MM\0\x2a\0\0\0\x08".to_vec();
        // Lay out IFD0, then GPS, then Exif, each followed by its own data.
        let sizes = [&ifd0[..], gps, exif_ifd].map(|d| 2 + 12 * d.len() + 4 + extra(d));
        let gps_at = 8 + sizes[0];
        let exif_at = gps_at + sizes[1];
        for e in &mut ifd0 {
            if e.tag == 0x8825 {
                e.data = u32::try_from(gps_at).unwrap().to_be_bytes().to_vec();
            }
            if e.tag == 0x8769 {
                e.data = u32::try_from(exif_at).unwrap().to_be_bytes().to_vec();
            }
        }
        for d in [&ifd0[..], gps, exif_ifd] {
            write_ifd(&mut tiff, d);
        }
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
        out.extend(u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend(app1);
        out.extend([0xff, 0xd9]);
        out
    }

    #[derive(Clone)]
    struct Entry {
        tag: u16,
        kind: u16,
        count: u32,
        data: Vec<u8>,
    }

    impl Entry {
        fn ascii(tag: u16, s: &str) -> Self {
            let mut data = s.as_bytes().to_vec();
            data.push(0);
            Self {
                tag,
                kind: 2,
                count: u32::try_from(data.len()).unwrap(),
                data,
            }
        }
        fn short(tag: u16, v: u16) -> Self {
            Self {
                tag,
                kind: 3,
                count: 1,
                data: v.to_be_bytes().to_vec(),
            }
        }
        fn long(tag: u16, v: u32) -> Self {
            Self {
                tag,
                kind: 4,
                count: 1,
                data: v.to_be_bytes().to_vec(),
            }
        }
        fn rationals(tag: u16, parts: &[(u32, u32)]) -> Self {
            let data: Vec<u8> = parts
                .iter()
                .flat_map(|(n, d)| [n.to_be_bytes(), d.to_be_bytes()])
                .flatten()
                .collect();
            Self {
                tag,
                kind: 5,
                count: u32::try_from(parts.len()).unwrap(),
                data,
            }
        }
    }

    fn extra(d: &[Entry]) -> usize {
        d.iter()
            .filter(|e| e.data.len() > 4)
            .map(|e| e.data.len())
            .sum()
    }

    fn write_ifd(tiff: &mut Vec<u8>, d: &[Entry]) {
        let start = tiff.len();
        let mut data_at = start + 2 + 12 * d.len() + 4;
        let mut data: Vec<u8> = Vec::new();
        tiff.extend(u16::try_from(d.len()).unwrap().to_be_bytes());
        for e in d {
            tiff.extend(e.tag.to_be_bytes());
            tiff.extend(e.kind.to_be_bytes());
            tiff.extend(e.count.to_be_bytes());
            if e.data.len() <= 4 {
                let mut v = e.data.clone();
                v.resize(4, 0);
                tiff.extend(v);
            } else {
                tiff.extend(u32::try_from(data_at).unwrap().to_be_bytes());
                data_at += e.data.len();
                data.extend(&e.data);
            }
        }
        tiff.extend([0, 0, 0, 0]);
        tiff.extend(data);
    }

    /// GPS entries for degrees, minutes, seconds with references.
    fn at(lat: (u32, u32, u32), ns: &str, lng: (u32, u32, u32), ew: &str) -> Vec<Entry> {
        vec![
            Entry::ascii(1, ns),
            Entry::rationals(2, &[(lat.0, 1), (lat.1, 1), (lat.2, 100)]),
            Entry::ascii(3, ew),
            Entry::rationals(4, &[(lng.0, 1), (lng.1, 1), (lng.2, 100)]),
        ]
    }

    #[test]
    fn reads_place_time_and_orientation() {
        let f = read(&jpeg(
            &[Entry::short(0x0112, 6)],
            &at((43, 25, 1800), "N", (89, 44, 2400), "W"),
            &[
                Entry::ascii(0x9003, "2026:06:14 17:42:09"),
                Entry::ascii(0x9291, "25"),
                Entry::ascii(0x9011, "-05:00"),
            ],
        ));
        assert_eq!(f.orientation, 6);
        // 43 + 25/60 + 18/3600, 89 + 44/60 + 24/3600, west is negative.
        assert_eq!(f.gps, Some([43.42167, -89.74]));
        assert_eq!(
            f.taken_at,
            Some(TakenAt {
                year: 2026,
                month: 6,
                day: 14,
                hour: 17,
                minute: 42,
                second: 9,
                millis: 250,
                offset_minutes: Some(-300),
            })
        );
    }

    #[test]
    fn south_and_east_and_no_offset() {
        let f = read(&jpeg(
            &[],
            &at((33, 51, 0), "S", (151, 12, 0), "E"),
            &[Entry::ascii(0x9003, "2025:12:31 23:59:60")],
        ));
        assert_eq!(f.orientation, 1);
        assert_eq!(f.gps, Some([-33.85, 151.2]));
        let t = f.taken_at.unwrap();
        assert_eq!((t.second, t.millis, t.offset_minutes), (60, 0, None));
    }

    #[test]
    fn a_photo_without_exif_gives_the_defaults() {
        assert_eq!(read(b""), ExifFacts::default());
        assert_eq!(read(&[0xff, 0xd8, 0xff, 0xd9]), ExifFacts::default());
        assert_eq!(read(b"not a jpeg at all"), ExifFacts::default());
        // EXIF with none of the fields.
        assert_eq!(
            read(&jpeg(&[Entry::short(0x0110, 1)], &[], &[])),
            ExifFacts::default()
        );
    }

    #[test]
    fn no_fix_and_nonsense_are_no_place() {
        // A camera with no fix writes 0, 0.
        assert_eq!(
            read(&jpeg(&[], &at((0, 0, 0), "N", (0, 0, 0), "E"), &[])).gps,
            None
        );
        // Out of range.
        assert_eq!(
            read(&jpeg(&[], &at((95, 0, 0), "N", (10, 0, 0), "E"), &[])).gps,
            None
        );
        assert_eq!(
            read(&jpeg(&[], &at((10, 0, 0), "N", (190, 0, 0), "E"), &[])).gps,
            None
        );
        // A zero denominator.
        let mut g = at((43, 0, 0), "N", (89, 0, 0), "W");
        g[1] = Entry::rationals(2, &[(43, 0), (0, 1), (0, 1)]);
        assert_eq!(read(&jpeg(&[], &g, &[])).gps, None);
        // Latitude without longitude.
        assert_eq!(
            read(&jpeg(&[], &at((43, 0, 0), "N", (89, 0, 0), "W")[..2], &[])).gps,
            None
        );
    }

    #[test]
    fn a_bad_orientation_is_upright() {
        assert_eq!(
            read(&jpeg(&[Entry::short(0x0112, 9)], &[], &[])).orientation,
            1
        );
        assert_eq!(
            read(&jpeg(&[Entry::short(0x0112, 0)], &[], &[])).orientation,
            1
        );
        assert_eq!(
            read(&jpeg(&[Entry::short(0x0112, 8)], &[], &[])).orientation,
            8
        );
    }

    #[test]
    fn dates_cameras_write_without_a_clock_are_no_time() {
        for s in [
            "0000:00:00 00:00:00",
            "                   ",
            "2026:13:01 10:00:00",
            "2026:02:00 10:00:00",
            "2026:02:01 24:00:00",
            "2026-02-01 10:00:00",
            "2026:02:01",
            "2026:0a:01 10:00:00",
        ] {
            assert_eq!(parse_date_time(s), None, "{s:?}");
        }
        assert!(parse_date_time("2026:02:01 10:00:00").is_some());
    }

    #[test]
    fn sub_seconds_and_offsets() {
        assert_eq!(parse_sub_sec("5"), 500);
        assert_eq!(parse_sub_sec("25"), 250);
        assert_eq!(parse_sub_sec("123456"), 123);
        assert_eq!(parse_sub_sec(""), 0);
        assert_eq!(parse_sub_sec("x"), 0);
        assert_eq!(parse_offset("+00:00"), Some(0));
        assert_eq!(parse_offset("+05:30"), Some(330));
        assert_eq!(parse_offset("-09:30"), Some(-570));
        for s in ["05:00", "+5:00", "+05:60", "+15:00", "+05-00", ""] {
            assert_eq!(parse_offset(s), None, "{s:?}");
        }
    }
}
