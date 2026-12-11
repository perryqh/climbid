//! Reading the identify request form.

use super::MAX_PHOTO_BYTES;
use super::error::ApiError;
use anyhow::Result;
use axum::extract::multipart::Multipart;
use climbid_engine_extract::wire;
use climbid_engine_matcher::identify::{Crop, MAX_CROPS};

// ---- Request ----

#[derive(Debug, Default)]
pub(crate) struct Form {
    pub(crate) photo: Option<Vec<u8>>,
    /// Features the phone extracted itself (`XFD1` wire bytes), sent instead
    /// of the photo (contract 2.3).
    pub(crate) features: Option<Vec<u8>>,
    /// With `features`: the SHA-256 of the JPEG the phone would send if the
    /// climber later asks to keep the photo, so the keep can be checked
    /// against this answer the way a photo upload's is.
    pub(crate) photo_sha256: Option<[u8; 32]>,
    /// "Look closer" (contract 2.4): features of up to `MAX_CROPS` zoomed-in
    /// parts of the photo, read at full resolution on the phone after the photo
    /// as taken matched nothing, sent instead of the photo or its features.
    pub(crate) crops: Vec<Vec<u8>>,
    /// Where each crop lies in the photo, as fractions `[x, y, w, h]`, in the
    /// order of `crops`.
    pub(crate) crop_rects: Vec<[f64; 4]>,
    pub(crate) lat: Option<f64>,
    pub(crate) lng: Option<f64>,
    pub(crate) accuracy_m: Option<f64>,
    pub(crate) heading_deg: Option<f64>,
    pub(super) keep_photo: bool,
    /// The answer a photo sent again belongs to: only the web page's "keep this
    /// photo" request reads it (`kept.rs`); identify ignores it.
    pub(crate) request_id: Option<String>,
}

impl Form {
    pub(crate) fn gps(&self) -> Result<Option<[f64; 2]>, ApiError> {
        match (self.lat, self.lng) {
            (Some(lat), Some(lng)) => Ok(Some([lat, lng])),
            (None, None) => Ok(None),
            _ => Err(ApiError::bad_request("send lat and lng together")),
        }
    }
}

pub(crate) fn number(name: &str, text: &str, min: f64, max: f64) -> Result<f64, ApiError> {
    let v: f64 = text
        .trim()
        .parse()
        .map_err(|_| ApiError::bad_request(format!("{name} is not a number")))?;
    if !v.is_finite() || v < min || v > max {
        return Err(ApiError::bad_request(format!(
            "{name} must be between {min} and {max}"
        )));
    }
    Ok(v)
}

pub(crate) async fn read_form(mut mp: Multipart) -> Result<Form, ApiError> {
    let mut f = Form::default();
    while let Some(field) = mp.next_field().await.map_err(ApiError::multipart)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "photo" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > MAX_PHOTO_BYTES {
                return Err(ApiError::too_large());
            }
            f.photo = Some(bytes.to_vec());
            continue;
        }
        if name == "features" || name == "crop" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > wire::MAX_LEN {
                return Err(ApiError::features_too_large());
            }
            if name == "features" {
                f.features = Some(bytes.to_vec());
            } else if f.crops.len() < MAX_CROPS {
                f.crops.push(bytes.to_vec());
            } else {
                return Err(ApiError::bad_request(format!(
                    "send at most {MAX_CROPS} crops"
                )));
            }
            continue;
        }
        if !matches!(
            name.as_str(),
            "lat"
                | "lng"
                | "accuracy_m"
                | "heading_deg"
                | "keep_photo"
                | "request_id"
                | "photo_sha256"
                | "crop_rect"
        ) {
            continue; // Unknown fields are ignored, so the app can send more later.
        }
        let text = field.text().await.map_err(ApiError::multipart)?;
        match name.as_str() {
            "lat" => f.lat = Some(number("lat", &text, -90.0, 90.0)?),
            "lng" => f.lng = Some(number("lng", &text, -180.0, 180.0)?),
            "accuracy_m" => f.accuracy_m = Some(number("accuracy_m", &text, 0.0, f64::MAX)?),
            "heading_deg" => {
                let h = number("heading_deg", &text, 0.0, 360.0)?;
                if h >= 360.0 {
                    return Err(ApiError::bad_request("heading_deg must be below 360"));
                }
                f.heading_deg = Some(h);
            }
            // Only an explicit "true" opts in.
            "keep_photo" => f.keep_photo = text.trim() == "true",
            "request_id" => f.request_id = Some(text.trim().to_string()),
            "photo_sha256" => f.photo_sha256 = Some(sha256_hex(&text)?),
            "crop_rect" => {
                if f.crop_rects.len() == MAX_CROPS {
                    return Err(ApiError::bad_request(format!(
                        "send at most {MAX_CROPS} crops"
                    )));
                }
                f.crop_rects.push(crop_rect(&text)?);
            }
            _ => unreachable!(),
        }
    }
    Ok(f)
}

/// A crop's place in the photo: "x,y,w,h", fractions of the upright photo.
pub(super) fn crop_rect(text: &str) -> Result<[f64; 4], ApiError> {
    let bad =
        || ApiError::bad_request("crop_rect must be x,y,w,h: a part of the photo, as fractions");
    let v: Vec<f64> = text
        .split(',')
        .map(|t| t.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| bad())?;
    let rect: [f64; 4] = v.try_into().map_err(|_| bad())?;
    if !Crop::valid_rect(rect) {
        return Err(bad());
    }
    Ok(rect)
}

/// 64 hex digits as the 32 bytes of a SHA-256.
fn sha256_hex(text: &str) -> Result<[u8; 32], ApiError> {
    let text = text.trim();
    let bad = || ApiError::bad_request("photo_sha256 must be 64 hex digits");
    if text.len() != 64 || !text.is_ascii() {
        return Err(bad());
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).map_err(|_| bad())?;
    }
    Ok(out)
}
