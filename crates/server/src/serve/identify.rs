//! The identify handler: `POST /v1/identify`.

use super::error::ApiError;
use super::form::{Form, read_form};
use super::{
    ClimbOut, ImageSize, Miss, PhotoStats, Server, Shaped, SuggestionOut, retake_hint, shape,
};
use anyhow::{Context, Result};
use axum::Json;
use axum::extract::State;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::http::HeaderMap;
use climbid_engine_extract::wire;
use climbid_engine_matcher::identify::{Crop, identify, identify_crops};
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_topo::pack::Pack;
use climbid_engine_topo::photo::{PhotoFacts, check_pixels};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// ---- Response ----

#[derive(Debug, Serialize)]
pub struct IdentifyResponse {
    pub request_id: String,
    pub status: &'static str,
    pub image: ImageSize,
    pub area_uuid: Option<String>,
    /// The wall's name, from the pack (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area_name: Option<String>,
    pub climbs: Vec<ClimbOut>,
    /// On a match with a boulder, its other problems: the ones `climbs` doesn't
    /// mark, left to right, for "Also on this boulder" (contract 2.5). Left out
    /// when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also_on_boulder: Vec<ProblemOut>,
    pub suggestions: Vec<SuggestionOut>,
    /// When nothing matched, what to change in the next photo (contract 1.2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retake: Option<&'static str>,
    /// A match that only just verified: the photo shows the wall from an angle or
    /// in a light the reference photos barely cover, so the page may offer to send
    /// it as a reference photo, if the climber agrees (contract 2.1). Left out
    /// when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new_view: bool,
    pub photo_kept: bool,
    /// Web page only, never the API: no wall was found and the photo wasn't kept,
    /// so the page may offer to keep it, for this many days, if the climber says
    /// yes (`POST /web/identify/keep`). Left out when there's no offer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_later_days: Option<u64>,
    /// Web page only, never the API: no wall was found and this server coaches
    /// photos, so the page may offer "Ask what went wrong"
    /// (`POST /web/identify/coach`, `coach.rs`). How many answers this account
    /// may still get today; 0 when a cap is reached. Left out without coaching.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coach_left: Option<u32>,
}

/// A boulder problem the answer names but doesn't mark (contract 2.5).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProblemOut {
    pub climb_uuid: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grade: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mountain_project_url: Option<String>,
}

/// Fills in what the pack knows: the wall's name, each climb's grade and
/// Mountain Project page, a boulder's unmarked problems, and the names of
/// "not sure" walls.
pub fn enrich(resp: &mut IdentifyResponse, pack: &Pack) {
    let area_name = |uuid: &str| pack.areas.get(uuid).map(|a| a.name.clone());
    resp.area_name = resp.area_uuid.as_deref().and_then(area_name);
    for c in &mut resp.climbs {
        c.grade = pack.climbs.get(&c.climb_uuid).and_then(|p| p.grade.clone());
        c.mountain_project_url = pack.climb_url(&c.climb_uuid);
    }
    resp.also_on_boulder = match resp.area_uuid.as_deref() {
        Some(area) if resp.status == "match" && pack.is_boulder_area(area) => pack
            .climbs_in(area)
            .into_iter()
            .filter(|p| p.boulder && !resp.climbs.iter().any(|c| c.climb_uuid == p.uuid))
            .map(|p| ProblemOut {
                climb_uuid: p.uuid.clone(),
                name: p.name.clone(),
                grade: p.grade.clone(),
                mountain_project_url: pack.climb_url(&p.uuid),
            })
            .collect(),
        _ => vec![],
    };
    for s in &mut resp.suggestions {
        s.name = area_name(&s.area_uuid);
    }
}

pub(super) fn request_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    h.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    format!("{:016x}", h.finish())
}

// ---- Handler ----

pub(super) async fn identify_handler(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let key = st.authorised(&headers).ok_or_else(ApiError::unauthorized)?;
    identify_as(st, key, mp, false, true).await
}

/// Runs one identification for an already authorised caller (`key` is its
/// rate-limit bucket). Shared by the API and the web page. Counts the outcome
/// and, for an answer, the matching time, for the health page. `offer_keep`:
/// an answer that finds no wall offers to keep the photo afterwards (the web
/// page; the key is then the account's). `features_ok`: the caller may send
/// features instead of the photo (see [`Server::phone_features`]).
pub(crate) async fn identify_as(
    st: Arc<Server>,
    key: [u8; 32],
    mp: Result<Multipart, MultipartRejection>,
    offer_keep: bool,
    features_ok: bool,
) -> Result<Json<IdentifyResponse>, ApiError> {
    let metrics = st.metrics.clone();
    match identify_timed(st, key, mp, offer_keep, features_ok).await {
        Ok((out, took)) => {
            metrics.record(
                climbid_engine_store::metrics::Outcome::of_status(out.status),
                Some(took),
            );
            Ok(out)
        }
        Err(e) => {
            metrics.record(e.outcome(), None);
            Err(e)
        }
    }
}

/// [`identify_as`], with how long the identification took once it had a slot
/// (the upload isn't counted: a slow phone connection isn't the server).
async fn identify_timed(
    st: Arc<Server>,
    key: [u8; 32],
    mp: Result<Multipart, MultipartRejection>,
    offer_keep: bool,
    features_ok: bool,
) -> Result<(Json<IdentifyResponse>, std::time::Duration), ApiError> {
    st.take(key, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    // Held until the photo is dropped, after the answer.
    let _upload = st.upload_permit().await?;
    // Read the upload before taking a slot: a slow phone connection shouldn't hold one.
    let form = read_form(mp).await?;
    if (form.features.is_some() || !form.crops.is_empty()) && !features_ok {
        return Err(ApiError::forbidden(
            "this server can't take features instead of the photo; send the photo",
        ));
    }
    let sent = if !form.crops.is_empty() {
        "crops"
    } else if form.features.is_some() {
        "features"
    } else {
        "photo"
    };
    let permit = st
        .slots
        .identify(st.slot_wait)
        .await
        .ok_or_else(ApiError::busy)?;
    let started = Instant::now();
    let rid = request_id();
    let st2 = st.clone();
    let rid2 = rid.clone();
    let (mut out, miss) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        run(&st2, form, rid2, offer_keep)
    })
    .await
    .map_err(ApiError::internal)??;
    let took = started.elapsed();
    if let Some(miss) = miss {
        st.misses.note(&out.request_id, key, miss, Instant::now());
        if st.keep_dir.is_some() {
            out.keep_later_days = Some(st.retention.keep_days);
        }
        if let Some(coach) = &st.coach {
            out.coach_left = Some(coach.left(&key));
        }
    }
    eprintln!(
        "identify {rid}: {} from={sent} climbs={} kept={} {} ms",
        out.status,
        out.climbs.len(),
        out.photo_kept,
        took.as_millis()
    );
    Ok((Json(out), took))
}

/// Does the work for one request. `form` (and with it the photo) is dropped on
/// return. With `offer_keep`, an answer that found no wall, and didn't keep the
/// photo, also comes with the photo's fingerprint, for a "keep it" that follows.
// `form` is taken by value on purpose: the photo must not outlive this call.
#[allow(clippy::needless_pass_by_value)]
pub(super) fn run(
    st: &Server,
    form: Form,
    request_id: String,
    offer_keep: bool,
) -> Result<(IdentifyResponse, Option<crate::kept::Miss>), ApiError> {
    let gps = form.gps()?;
    let Sent {
        query,
        image,
        exif_gps,
        photo,
        fingerprint,
    } = Sent::of(&form)?;
    let stats = match &query {
        Query::Whole(q) => PhotoStats::of(q),
        Query::Crops(c) => PhotoStats::of_crops(c.iter().map(|c| &c.features)),
    };
    let deleted = st.changes.deleted();
    let skip: Vec<&str> = deleted.iter().map(String::as_str).collect();
    let index = st
        .index
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = match query {
        Query::Whole(query) => identify(
            &index,
            &query,
            gps.or(exif_gps),
            &skip,
            st.radius_m,
            &st.params,
        ),
        Query::Crops(crops) => identify_crops(
            &index,
            &crops,
            gps.or(exif_gps),
            &skip,
            st.radius_m,
            &st.params,
        ),
    };
    let shaped = shape(&id, st.radius_m, &st.params);
    let retake = retake_hint(&Miss::of(
        &id,
        &shaped,
        stats,
        gps.or(exif_gps),
        form.accuracy_m,
    ));
    let Shaped {
        status,
        new_view,
        area_uuid,
        climbs,
        suggestions,
    } = shaped;
    let mut resp = IdentifyResponse {
        request_id,
        status,
        image,
        area_uuid,
        area_name: None,
        climbs,
        also_on_boulder: vec![],
        suggestions,
        retake,
        new_view,
        photo_kept: false,
        keep_later_days: None,
        coach_left: None,
    };
    if let Some(pack) = st.desk.as_ref().and_then(|d| d.pack()) {
        enrich(&mut resp, &pack);
    }
    if form.keep_photo
        && let Some(photo) = photo
        && let Some(dir) = &st.keep_dir
        // Nearly out of disk: answer as usual, but don't keep the photo.
        && st.storage.room(dir)
    {
        match keep(dir, photo, &form, gps, &resp) {
            Ok(()) => resp.photo_kept = true,
            Err(e) => eprintln!("identify {}: could not keep photo: {e:#}", resp.request_id),
        }
    }
    // Remembered for a "keep this photo" or an "ask what went wrong" that follows.
    let follow_up = st.keep_dir.is_some() || st.coach.is_some();
    let miss = (offer_keep && follow_up && !resp.photo_kept && resp.status != "match")
        .then_some(fingerprint)
        .flatten()
        .map(|sha| crate::kept::Miss::of(sha, &resp));
    Ok((resp, miss))
}

/// What identify runs on: the photo as taken, or zoomed-in crops of it.
enum Query {
    Whole(Extracted),
    Crops(Vec<Crop>),
}

/// What one request is matched with, from its photo, the features the phone
/// extracted, or the phone's crops of it (exactly one of the three).
pub(super) struct Sent<'a> {
    query: Query,
    /// The upright size lines are fractions of: the photo's, or the working
    /// image's the features came from (the same shape, so the same fractions).
    image: ImageSize,
    /// The photo's own location, when it has one. Features carry none.
    exif_gps: Option<[f64; 2]>,
    /// The photo, which is kept only on opt-in. None for features.
    photo: Option<&'a [u8]>,
    /// What a later "keep this photo" must send: the photo's SHA-256, or the one
    /// the phone sent with its features. None: no keep can follow.
    fingerprint: Option<[u8; 32]>,
}

impl<'a> Sent<'a> {
    pub(super) fn of(form: &'a Form) -> Result<Self, ApiError> {
        if !form.crops.is_empty() || !form.crop_rects.is_empty() {
            if form.photo.is_some() || form.features.is_some() {
                return Err(ApiError::bad_request(
                    "send crops on their own, without the photo or its features",
                ));
            }
            return Self::crops(form);
        }
        match (form.photo.as_deref(), form.features.as_deref()) {
            (Some(_), Some(_)) => Err(ApiError::bad_request(
                "send a photo or its features, not both",
            )),
            (None, None) => Err(ApiError::bad_request("no photo part")),
            (Some(photo), None) => Self::photo(photo),
            (None, Some(bytes)) => {
                let f = wire::decode(bytes).map_err(|e| {
                    ApiError::bad_request(format!("the features are malformed: {e:#}"))
                })?;
                Ok(Self {
                    image: ImageSize {
                        width: f.width,
                        height: f.height,
                    },
                    query: Query::Whole(Extracted::from_wire(f)),
                    exif_gps: None,
                    photo: None,
                    fingerprint: form.photo_sha256,
                })
            }
        }
    }

    /// Crops read on the phone: each one's features and where it lies. The
    /// image size answered is the whole photo's at the first crop's
    /// resolution, so lines (fractions of the whole photo) draw the same.
    pub(super) fn crops(form: &'a Form) -> Result<Self, ApiError> {
        if form.crops.len() != form.crop_rects.len() {
            return Err(ApiError::bad_request(
                "send one crop_rect for each crop, in the same order",
            ));
        }
        let crops = form
            .crops
            .iter()
            .zip(&form.crop_rects)
            .map(|(bytes, &rect)| {
                let f = wire::decode(bytes).map_err(|e| {
                    ApiError::bad_request(format!("a crop's features are malformed: {e:#}"))
                })?;
                Ok(Crop {
                    features: Extracted::from_wire(f),
                    rect,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        let first = &crops[0];
        let side = |v: u32, frac: f64| (f64::from(v) / frac).round() as u32;
        Ok(Self {
            image: ImageSize {
                width: side(first.features.width, first.rect[2]),
                height: side(first.features.height, first.rect[3]),
            },
            query: Query::Crops(crops),
            exif_gps: None,
            photo: None,
            fingerprint: form.photo_sha256,
        })
    }

    pub(super) fn photo(photo: &'a [u8]) -> Result<Self, ApiError> {
        if !photo.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return Err(ApiError::bad_request("the photo must be a JPEG"));
        }
        let facts = PhotoFacts::from_bytes(photo)
            .map_err(|_| ApiError::bad_request("the photo is not a readable JPEG"))?;
        check_pixels(facts.raw_width, facts.raw_height)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let query = Extracted::from_bytes(photo)
            .map_err(|_| ApiError::bad_request("the photo is not a readable JPEG"))?;
        Ok(Self {
            query: Query::Whole(query),
            image: ImageSize {
                width: facts.width,
                height: facts.height,
            },
            exif_gps: facts.gps,
            photo: Some(photo),
            fingerprint: Some(Sha256::digest(photo).into()),
        })
    }
}

/// Writes an opted-in photo and its consent record: `<id>.jpg` and `<id>.json`.
pub(super) fn keep(
    dir: &Path,
    photo: &[u8],
    form: &Form,
    gps: Option<[f64; 2]>,
    resp: &IdentifyResponse,
) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let record = serde_json::json!({
        "request_id": resp.request_id,
        "consent": "keep_photo=true",
        "received_unix": SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
        "gps": gps,
        "accuracy_m": form.accuracy_m,
        "heading_deg": form.heading_deg,
        "status": resp.status,
        "area_uuid": resp.area_uuid,
        "climbs": resp.climbs.iter().map(|c| &c.climb_uuid).collect::<Vec<_>>(),
    });
    std::fs::write(dir.join(format!("{}.jpg", resp.request_id)), photo)?;
    std::fs::write(
        dir.join(format!("{}.json", resp.request_id)),
        serde_json::to_string_pretty(&record)?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::test_fixtures::{KEY, post, server_waiting};
    use crate::serve::{RETAKE_CODES, SLOT_WAIT, app};
    use crate::testing::photos::{AT, assert_fits, fields, jpeg, near};
    use axum::http::{StatusCode, header};
    use climbid_engine_matcher::transfer::Params;
    use std::time::Duration;

    #[test]
    fn contract_examples_fit_the_contract() {
        let text = include_str!("../../../../contracts/identify-v1.yaml");
        let doc: serde_json::Value = serde_norway::from_str(text).unwrap();
        let examples = &doc["paths"]["/v1/identify"]["post"]["responses"]["200"]["content"]["application/json"]
            ["examples"];
        for name in ["match", "boulder_match", "no_match", "not_sure"] {
            assert_fits("IdentifyResponse", &examples[name]["value"]);
        }
    }

    #[test]
    fn not_sure_names_walls_without_lines() {
        use climbid_engine_matcher::identify::{Candidate, Identification, Verdict};
        let cand = |r: &str, area: Option<&str>, inliers| Candidate {
            reference: r.into(),
            distance_m: Some(20.0),
            matches: 200,
            inliers,
            inlier_ratio: 0.1,
            spread: 0.08,
            warp: None,
            same_rock: false,
            area_uuid: area.map(str::to_string),
            centre: None,
            scale: 1.0,
        };
        let id = Identification {
            gps: Some(AT),
            candidates: vec![
                cand("a1", Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"), 30),
                cand("untagged", None, 25),
                cand("b", Some("7e6d5c4b-3a2f-5e1d-8c9b-0a1f2e3d4c5b"), 20),
            ],
            out_of_range: 0,
            fell_back: false,
            verdict: Verdict::Unsure {
                top: vec!["a1".into(), "untagged".into(), "b".into()],
            },
            lines: vec![],
            crop: None,
        };
        let s = shape(&id, 150.0, &Params::default());
        let v = serde_json::to_value(IdentifyResponse {
            request_id: "r".into(),
            status: s.status,
            image: ImageSize {
                width: 3,
                height: 4,
            },
            area_uuid: s.area_uuid,
            area_name: None,
            climbs: s.climbs,
            also_on_boulder: vec![],
            suggestions: s.suggestions,
            retake: None,
            new_view: false,
            photo_kept: false,
            keep_later_days: None,
            coach_left: None,
        })
        .unwrap();
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["status"], "no_match");
        assert_eq!(v["area_uuid"], serde_json::Value::Null);
        assert_eq!(v["climbs"], serde_json::json!([]));
        // The untagged reference names no wall, so it's skipped.
        assert_eq!(
            v["suggestions"],
            serde_json::json!([
                {"area_uuid": "0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10"},
                {"area_uuid": "7e6d5c4b-3a2f-5e1d-8c9b-0a1f2e3d4c5b"}
            ])
        );
    }

    #[test]
    fn a_match_on_a_narrow_spread_says_new_view_and_a_wide_one_says_nothing() {
        use climbid_engine_matcher::Warp;
        use climbid_engine_matcher::identify::{Candidate, Identification, Verdict};
        let matched = |spread: f64| {
            let id = Identification {
                gps: Some(AT),
                crop: None,
                candidates: vec![Candidate {
                    reference: "a".into(),
                    distance_m: Some(20.0),
                    matches: 600,
                    inliers: 200,
                    inlier_ratio: 0.33,
                    spread,
                    warp: Some(Warp {
                        folds: false,
                        scale: 1.0,
                        scale_range: 1.5,
                        anisotropy: 1.2,
                    }),
                    same_rock: true,
                    area_uuid: Some("0b7a0e3c-2f1e-5c8a-9d7b-3a1c6e2f4b10".into()),
                    centre: None,
                    scale: 1.0,
                }],
                out_of_range: 0,
                fell_back: false,
                verdict: Verdict::Match {
                    reference: "a".into(),
                },
                lines: vec![],
            };
            let s = shape(&id, 150.0, &Params::default());
            serde_json::to_value(IdentifyResponse {
                request_id: "r".into(),
                status: s.status,
                image: ImageSize {
                    width: 3,
                    height: 4,
                },
                area_uuid: s.area_uuid,
                area_name: None,
                climbs: s.climbs,
                also_on_boulder: vec![],
                suggestions: s.suggestions,
                retake: None,
                new_view: s.new_view,
                photo_kept: false,
                keep_later_days: None,
                coach_left: None,
            })
            .unwrap()
        };
        let narrow = matched(0.2);
        assert_fits("IdentifyResponse", &narrow);
        assert_eq!(narrow["status"], "match");
        assert_eq!(narrow["new_view"], true);
        let wide = matched(0.5);
        assert_fits("IdentifyResponse", &wide);
        assert_eq!(wide["status"], "match");
        assert!(wide.get("new_view").is_none(), "{wide}");
    }

    #[test]
    fn the_pack_names_walls_and_links_climbs_to_mountain_project() {
        use climbid_engine_topo::pack::testing::*;
        let mut pack = Pack::from_connection(&connection()).unwrap();
        pack.mountain_project
            .insert(BIG_FLAT_IRON.into(), "105732012".into());
        let climb = |uuid: &str| ClimbOut {
            climb_uuid: uuid.into(),
            name: "From the sidecar".into(),
            tier: "legend_only",
            line: None,
            grade: None,
            mountain_project_url: None,
            sit_start: false,
        };
        let mut resp = IdentifyResponse {
            request_id: "r".into(),
            status: "match",
            image: ImageSize {
                width: 3,
                height: 4,
            },
            area_uuid: Some(FLATIRON.into()),
            area_name: None,
            climbs: vec![
                climb(BIG_FLAT_IRON),
                climb(THE_FLATIRON),
                climb("local:new"),
            ],
            also_on_boulder: vec![],
            suggestions: vec![],
            retake: None,
            new_view: false,
            photo_kept: false,
            keep_later_days: None,
            coach_left: None,
        };
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["area_name"], "4. Flatiron");
        assert_eq!(
            v["climbs"][0]["mountain_project_url"],
            "https://www.mountainproject.com/route/105732012"
        );
        assert_eq!(v["climbs"][0]["grade"], "5.4");
        // No id in the pack, or a climb the pack doesn't list: no link, no grade.
        assert!(v["climbs"][1].get("mountain_project_url").is_none());
        assert_eq!(v["climbs"][1]["grade"], "5.6");
        assert!(v["climbs"][2].get("grade").is_none());

        resp.status = "no_match";
        resp.area_uuid = None;
        resp.climbs.clear();
        resp.suggestions = vec![
            SuggestionOut {
                area_uuid: PEDESTAL.into(),
                name: None,
            },
            SuggestionOut {
                area_uuid: "not-in-the-pack".into(),
                name: None,
            },
        ];
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert_fits("IdentifyResponse", &v);
        assert!(v.get("area_name").is_none());
        assert_eq!(
            v["suggestions"],
            serde_json::json!([
                {"area_uuid": PEDESTAL, "name": "05: Pedestal Buttress"},
                {"area_uuid": "not-in-the-pack"}
            ])
        );
    }

    #[test]
    fn a_boulder_match_lists_the_problems_it_does_not_mark() {
        use climbid_engine_topo::pack::testing::*;
        let mut pack = Pack::from_connection(&with_boulder()).unwrap();
        pack.mountain_project
            .insert(EGG_STAND.into(), "120000001".into());
        let marked = ClimbOut {
            climb_uuid: EGG_SIT.into(),
            name: "Egg Sit".into(),
            tier: "solid",
            line: None,
            grade: None,
            mountain_project_url: None,
            sit_start: true,
        };
        let mut resp = IdentifyResponse {
            request_id: "r".into(),
            status: "match",
            image: ImageSize {
                width: 3,
                height: 4,
            },
            area_uuid: Some(EGG.into()),
            area_name: None,
            climbs: vec![marked],
            also_on_boulder: vec![],
            suggestions: vec![],
            retake: None,
            new_view: false,
            photo_kept: false,
            keep_later_days: None,
            coach_left: None,
        };
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert_fits("IdentifyResponse", &v);
        assert_eq!(v["area_name"], "The Egg");
        assert_eq!(v["climbs"][0]["sit_start"], true);
        assert_eq!(
            v["also_on_boulder"],
            serde_json::json!([{
                "climb_uuid": EGG_STAND, "name": "Egg Stand", "grade": "V1",
                "mountain_project_url": "https://www.mountainproject.com/route/120000001"
            }])
        );

        // Nothing marked yet: every problem is listed, left to right.
        resp.climbs.clear();
        enrich(&mut resp, &pack);
        let names: Vec<&str> = resp
            .also_on_boulder
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["Egg Stand", "Egg Sit"]);

        // A wall of routes, or no match, lists none.
        resp.area_uuid = Some(FLATIRON.into());
        enrich(&mut resp, &pack);
        assert_eq!(resp.also_on_boulder.len(), 0);
        resp.area_uuid = Some(EGG.into());
        resp.status = "no_match";
        enrich(&mut resp, &pack);
        let v = serde_json::to_value(&resp).unwrap();
        assert!(v.get("also_on_boulder").is_none(), "{v}");
    }

    #[test]
    fn every_retake_code_is_one_the_contract_lists() {
        // Which code fits which miss is tested beside retake_hint (matcher crate).
        for code in RETAKE_CODES {
            let v = serde_json::json!({
                "request_id": "r", "status": "no_match", "image": {"width": 1, "height": 1},
                "area_uuid": null, "climbs": [], "suggestions": [], "retake": code, "photo_kept": false
            });
            assert_fits("IdentifyResponse", &v);
        }
    }

    #[test]
    fn the_identify_page_has_words_for_every_retake_code() {
        let page = include_str!("../../web/app/identify.js");
        let table = &page[page.find("const RETAKE = {").unwrap()..];
        let table = &table[..table.find("};").unwrap()];
        for code in RETAKE_CODES {
            assert!(
                table.contains(&format!("\n  {code}: \"")),
                "identify.js RETAKE has no words for {code}"
            );
        }
    }

    #[tokio::test]
    async fn an_identify_holds_its_upload_permit_while_it_waits_for_a_slot() {
        let st = Arc::new(
            Arc::into_inner(server_waiting(SLOT_WAIT))
                .unwrap()
                .with_max_uploads(1),
        );
        let held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let (slots, uploads) = (st.slots.clone(), st.uploads.clone());
        let app = app(st);
        let req =
            tokio::spawn(
                async move { post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await },
            );
        crate::testing::wait_until("identify to wait for the slot", || slots.waiting() == 1).await;
        // Its photo is in memory, so it still counts against the cap.
        assert_eq!(uploads.available_permits(), 0);
        drop(held);
        let (status, _, v) = req.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(uploads.available_permits(), 1);
    }

    #[tokio::test]
    async fn busy_when_every_slot_stays_taken_past_the_wait() {
        let st = server_waiting(Duration::from_millis(150));
        let _held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let app = app(st);
        let started = Instant::now();
        let (status, headers, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "answered before the wait"
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_fits("Error", &v);
        assert_eq!(v["error"]["code"], "busy");
        assert_eq!(headers[header::RETRY_AFTER], "5");
    }

    #[tokio::test]
    async fn with_no_wait_a_taken_slot_is_busy_at_once() {
        let st = server_waiting(Duration::ZERO);
        let _held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let app = app(st);
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(v["error"]["code"], "busy");
    }

    #[tokio::test]
    async fn identify_waits_for_a_slot_freed_within_the_wait() {
        let st = server_waiting(SLOT_WAIT);
        let held = st.slots.sem.clone().try_acquire_owned().unwrap();
        let slots = st.slots.clone();
        let app = app(st);
        let req =
            tokio::spawn(
                async move { post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await },
            );
        // The request reads its photo, then waits for the slot.
        crate::testing::wait_until("identify to wait for the slot", || slots.waiting() == 1).await;
        drop(held);
        let (status, _, v) = req.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["status"], "match");
        assert_eq!(slots.waiting(), 0, "the waiting count is given back");
    }

    #[tokio::test]
    async fn identify_leaves_out_a_photo_deleted_but_not_yet_dropped() {
        let st = server_waiting(SLOT_WAIT);
        st.changes.record("wall", true);
        let app = app(st.clone());
        let (status, _, v) = post(&app, Some(KEY), Some(&jpeg(7)), &fields(&near())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_ne!(v["status"], "match", "matched a deleted photo: {v}");
        assert_eq!(st.index.read().unwrap().references.len(), 1);
    }
}
