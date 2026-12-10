//! Keeping a photo that Identify couldn't place, when the climber says yes after
//! seeing the answer.
//!
//! The server throws a photo away once it has answered, unless the request opted
//! in up front (`keep_photo=true`). On the web Identify page a climber only knows
//! the photo would help after the answer says no wall was found, so that answer
//! offers "Keep this photo to help improve ClimbID". If they tap it, the page
//! sends the same photo again to `POST /web/identify/keep` with the answer's
//! request id, and it's kept in `--keep-dir` like an up-front opt-in: the same
//! `<id>.jpg` and `<id>.json` consent record, deleted after `--keep-days`.
//!
//! Privacy: until the climber taps it, nothing of the photo stays. The server
//! remembers only, for each no-match answer and for [`WINDOW`], the photo's
//! SHA-256 fingerprint, whose account asked, and what the answer was. That's
//! what makes the second request an answer to *that* identify, by *that*
//! account, with *that* photo, rather than a free upload slot. No photo, place
//! or account name is held.
//!
//! Super admins see kept photos on `/kept`, newest first, and can delete one.

use crate::serve::{ApiError, IdentifyResponse, Server, read_form};
use crate::web::{account_key, asset, page, web_super_admin, web_user};
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long after a no-match answer its photo may still be kept.
pub const WINDOW: Duration = Duration::from_secs(24 * 3600);
/// The most no-match answers remembered at once; the oldest go first.
pub const MAX_REMEMBERED: usize = 5000;
/// The most kept photos the list shows.
const LIST_MAX: usize = 300;

const KEPT_HTML: &str = include_str!("../web/app/kept.html");
const KEPT_JS: &str = include_str!("../web/app/kept.js");

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/web/identify/keep", post(keep_after))
        .route("/kept", get(|s| page(s, KEPT_HTML)))
        .route(
            "/web/kept.js",
            get(|s| asset(s, "text/javascript", KEPT_JS)),
        )
        .route("/web/kept", get(list))
        .route("/web/kept/{id}", delete(remove))
        .route("/web/kept/{id}/photo", get(photo))
}

// ---- Remembered answers ----

/// A no-match answer whose photo the climber may still ask to keep.
#[derive(Debug, Clone)]
pub struct Miss {
    photo_sha: [u8; 32],
    status: &'static str,
    /// Walls the answer said it might be (area uuids).
    suggestions: Vec<String>,
}

impl Miss {
    pub(crate) fn of(photo: &[u8], resp: &IdentifyResponse) -> Self {
        Self {
            photo_sha: Sha256::digest(photo).into(),
            status: resp.status,
            suggestions: resp
                .suggestions
                .iter()
                .map(|s| s.area_uuid.clone())
                .collect(),
        }
    }
}

struct Noted {
    owner: [u8; 32],
    miss: Miss,
    at: Instant,
}

/// Why a photo can't be kept.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// No such answer for this account, or it's older than [`WINDOW`], or its
    /// photo was kept already.
    Gone,
    /// Not the photo that answer was for.
    OtherPhoto,
}

/// No-match answers, by request id, for [`WINDOW`].
#[derive(Default)]
pub struct Misses {
    noted: Mutex<HashMap<String, Noted>>,
}

impl Misses {
    /// Remembers that `request_id`, asked by `owner`, found no wall.
    pub(crate) fn note(&self, request_id: &str, owner: [u8; 32], miss: Miss, now: Instant) {
        let mut noted = self.noted.lock().unwrap_or_else(|e| e.into_inner());
        noted.retain(|_, n| now.saturating_duration_since(n.at) < WINDOW);
        while noted.len() >= MAX_REMEMBERED {
            let Some(oldest) = noted
                .iter()
                .min_by_key(|(_, n)| n.at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            noted.remove(&oldest);
        }
        noted.insert(
            request_id.to_string(),
            Noted {
                owner,
                miss,
                at: now,
            },
        );
    }

    /// Whether `owner` has any answer within [`WINDOW`] of `now` whose photo it
    /// may still keep.
    pub(crate) fn has_any(&self, owner: [u8; 32], now: Instant) -> bool {
        let noted = self.noted.lock().unwrap_or_else(|e| e.into_inner());
        noted
            .values()
            .any(|n| n.owner == owner && now.saturating_duration_since(n.at) < WINDOW)
    }

    /// The answer `request_id`, if `owner` asked it within [`WINDOW`] of `now`
    /// and `photo` is the photo it was for. Taken: a photo is kept once.
    pub(crate) fn take(
        &self,
        request_id: &str,
        owner: [u8; 32],
        photo: &[u8],
        now: Instant,
    ) -> Result<Miss, Refused> {
        let mut noted = self.noted.lock().unwrap_or_else(|e| e.into_inner());
        let Some(n) = noted.get(request_id) else {
            return Err(Refused::Gone);
        };
        // Someone else's answer looks the same as none at all.
        if n.owner != owner {
            return Err(Refused::Gone);
        }
        if now.saturating_duration_since(n.at) >= WINDOW {
            noted.remove(request_id);
            return Err(Refused::Gone);
        }
        let sha: [u8; 32] = Sha256::digest(photo).into();
        if sha != n.miss.photo_sha {
            return Err(Refused::OtherPhoto);
        }
        Ok(noted.remove(request_id).expect("just found").miss)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.noted.lock().unwrap().len()
    }
}

// ---- Keeping ----

fn gone() -> ApiError {
    ApiError::gone(
        "that answer is too old, or its photo was kept already; \
         identify the photo again to keep it",
    )
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct KeptOut {
    kept: bool,
    /// Days until the photo is deleted.
    keep_days: u64,
}

/// `POST /web/identify/keep`: the climber said yes to keeping the photo of a
/// no-match answer. Multipart: `request_id`, `photo` (the same bytes sent to
/// identify), and the same `lat`, `lng`, `accuracy_m`, `heading_deg` if any.
async fn keep_after(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Json<KeptOut>, ApiError> {
    let who = web_user(&st, &headers, true)?;
    let Some(dir) = st.keep_dir.clone() else {
        return Err(ApiError::not_found("this server doesn't keep photos"));
    };
    let owner = account_key(&who);
    // Before reading the upload: an account with no answer to keep a photo of
    // can't make the server read one, and a loop draws on its identify allowance.
    if !st.misses.has_any(owner, Instant::now()) {
        return Err(gone());
    }
    st.take(owner, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let _upload = st.upload_permit().await?;
    let form = read_form(mp).await?;
    let gps = form.gps()?;
    let request_id = form
        .request_id
        .clone()
        .filter(|r| valid_id(r))
        .ok_or_else(|| ApiError::bad_request("no request_id, or not one identify gave"))?;
    let photo = form
        .photo
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("no photo part"))?;
    if !st.storage.room(&dir) {
        return Err(ApiError::storage_full());
    }
    let miss = st
        .misses
        .take(&request_id, owner, photo, Instant::now())
        .map_err(|r| match r {
            Refused::Gone => gone(),
            Refused::OtherPhoto => {
                ApiError::bad_request("that isn't the photo that was identified")
            }
        })?;
    let record = serde_json::json!({
        "request_id": request_id,
        // The climber tapped "Keep this photo" on the answer.
        "consent": "keep_after_answer",
        "received_unix": unix_now(),
        "gps": gps,
        "accuracy_m": form.accuracy_m,
        "heading_deg": form.heading_deg,
        "status": miss.status,
        "area_uuid": null,
        "climbs": [],
        "suggestions": miss.suggestions,
    });
    let written = (|| -> anyhow::Result<()> {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{request_id}.jpg")), photo)?;
        std::fs::write(
            dir.join(format!("{request_id}.json")),
            serde_json::to_string_pretty(&record)?,
        )?;
        Ok(())
    })();
    if let Err(e) = written {
        // Put the answer back, so a retry can keep it.
        st.misses.note(&request_id, owner, miss, Instant::now());
        return Err(ApiError::internal(format!(
            "keeping photo {request_id}: {e:#}"
        )));
    }
    eprintln!("identify {request_id}: photo kept after the answer");
    Ok(Json(KeptOut {
        kept: true,
        keep_days: st.retention.keep_days,
    }))
}

/// Request ids are 16 hex digits; nothing else names a file here.
fn valid_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---- The list, for super admins ----

#[derive(Debug, Serialize)]
struct KeptList {
    keep_days: u64,
    photos: Vec<serde_json::Value>,
    /// More were kept than the list shows.
    more: bool,
}

/// `GET /web/kept`: kept identify photos' consent records, newest first, each
/// with its `id`. Super admins only.
async fn list(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
) -> Result<Json<KeptList>, ApiError> {
    web_super_admin(&st, &headers, false)?;
    let mut photos = Vec::new();
    if let Some(dir) = &st.keep_dir {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => Some(e),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(ApiError::internal(e)),
        };
        for entry in entries.into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            if !valid_id(id) || !dir.join(format!("{id}.jpg")).is_file() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(serde_json::Value::Object(mut rec)) = serde_json::from_str(&text) else {
                continue;
            };
            rec.insert("id".into(), id.into());
            photos.push(serde_json::Value::Object(rec));
        }
    }
    let when = |v: &serde_json::Value| v["received_unix"].as_u64().unwrap_or(0);
    photos.sort_by_key(|v| std::cmp::Reverse(when(v)));
    let more = photos.len() > LIST_MAX;
    photos.truncate(LIST_MAX);
    Ok(Json(KeptList {
        keep_days: st.retention.keep_days,
        photos,
        more,
    }))
}

/// `GET /web/kept/{id}/photo`: one kept photo. Super admins only.
async fn photo(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    web_super_admin(&st, &headers, false)?;
    let missing = || ApiError::not_found("no such kept photo");
    let dir = st.keep_dir.as_ref().ok_or_else(missing)?;
    if !valid_id(&id) {
        return Err(missing());
    }
    let bytes = std::fs::read(dir.join(format!("{id}.jpg"))).map_err(|_| missing())?;
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}

/// `DELETE /web/kept/{id}`: deletes a kept photo and its record, before
/// retention would. Super admins only.
async fn remove(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    web_super_admin(&st, &headers, true)?;
    let missing = || ApiError::not_found("no such kept photo");
    let dir = st.keep_dir.as_ref().ok_or_else(missing)?;
    if !valid_id(&id) {
        return Err(missing());
    }
    let jpg = dir.join(format!("{id}.jpg"));
    if !jpg.is_file() {
        return Err(missing());
    }
    std::fs::remove_file(&jpg).map_err(ApiError::internal)?;
    let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
    eprintln!("kept photo {id} deleted by a super admin");
    Ok(Json(serde_json::json!({ "deleted": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve::tests::{AT, form, jpeg};
    use crate::web::tests::{
        CRAG, EVIL, FRIEND, ORIGIN, Opts, PERRY, build, get, json, send, signed_in,
    };
    use axum::body::Body;
    use axum::http::{Request, StatusCode};

    fn miss(seed: u8) -> Miss {
        Miss {
            photo_sha: Sha256::digest([seed]).into(),
            status: "no_match",
            suggestions: vec![],
        }
    }

    // ---- Misses ----

    #[test]
    fn an_answer_is_kept_once_by_its_owner_with_its_photo_within_the_window() {
        let m = Misses::default();
        let t = Instant::now();
        let (me, them) = ([1; 32], [2; 32]);
        m.note("a", me, miss(7), t);
        // Someone else, or another photo: refused, and the answer stays.
        assert_eq!(m.take("a", them, &[7], t).unwrap_err(), Refused::Gone);
        assert_eq!(m.take("a", me, &[8], t).unwrap_err(), Refused::OtherPhoto);
        assert_eq!(m.take("nope", me, &[7], t).unwrap_err(), Refused::Gone);
        // The right one: kept, and only once.
        assert_eq!(m.take("a", me, &[7], t).unwrap().status, "no_match");
        assert_eq!(m.take("a", me, &[7], t).unwrap_err(), Refused::Gone);
    }

    #[test]
    fn an_answer_past_the_window_is_gone() {
        let m = Misses::default();
        let t = Instant::now();
        m.note("a", [1; 32], miss(7), t);
        m.note("b", [1; 32], miss(7), t);
        let late = t + WINDOW;
        assert_eq!(m.take("a", [1; 32], &[7], late).unwrap_err(), Refused::Gone);
        assert!(
            m.take("b", [1; 32], &[7], late - Duration::from_secs(1))
                .is_ok()
        );
        // Old answers are forgotten when new ones come in.
        m.note("c", [1; 32], miss(7), t);
        m.note("d", [1; 32], miss(7), late);
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn only_so_many_answers_are_remembered_and_the_oldest_go_first() {
        let m = Misses::default();
        let t = Instant::now();
        for i in 0..MAX_REMEMBERED + 3 {
            m.note(
                &format!("{i}"),
                [1; 32],
                miss(7),
                t + Duration::from_millis(i as u64),
            );
        }
        assert_eq!(m.len(), MAX_REMEMBERED);
        for i in 0..3 {
            assert_eq!(
                m.take(&format!("{i}"), [1; 32], &[7], t).unwrap_err(),
                Refused::Gone
            );
        }
        assert!(m.take("3", [1; 32], &[7], t).is_ok());
    }

    #[test]
    fn only_identify_request_ids_name_files() {
        assert!(valid_id("0123456789abcdef"));
        for bad in [
            "",
            "0123456789ABCDEF",
            "../../etc/passwd",
            "0123456789abcde",
            "0123456789abcdefa",
            "0123456789abcdeg",
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    // ---- Routes ----

    fn post(
        path: &str,
        cookie: &str,
        origin: &str,
        photo: &[u8],
        fs: &[(&str, &str)],
    ) -> Request<Body> {
        let (ct, body) = form(Some(photo), fs);
        Request::post(path)
            .header(header::CONTENT_TYPE, ct)
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, origin)
            .body(Body::from(body))
            .unwrap()
    }

    fn app(keep: Option<&std::path::Path>) -> axum::Router {
        build(Opts {
            references: true,
            keep_dir: keep.map(|k| k.to_path_buf()),
            ..Default::default()
        })
    }

    /// Identifies `photo` on the web page as `cookie`; returns the answer.
    async fn identify(app: &axum::Router, cookie: &str, photo: &[u8]) -> serde_json::Value {
        let (s, _, body) = send(app, post("/web/identify", cookie, ORIGIN, photo, &[])).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        json(&body)
    }

    fn files(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[tokio::test]
    async fn a_no_match_answer_offers_to_keep_and_nothing_is_kept_until_asked() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(Some(dir.path()));
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(99); // not the reference wall
        let r = identify(&app, &c, &photo).await;
        assert_ne!(r["status"], "match", "{r}");
        assert_eq!(r["photo_kept"], false);
        assert_eq!(r["keep_later_days"], 90);
        // The answer alone keeps nothing.
        assert!(files(dir.path()).is_empty(), "{:?}", files(dir.path()));

        let rid = r["request_id"].as_str().unwrap();
        let lat = AT[0].to_string();
        let lng = AT[1].to_string();
        let fs = [
            ("request_id", rid),
            ("lat", lat.as_str()),
            ("lng", lng.as_str()),
            ("accuracy_m", "12"),
        ];
        let (s, _, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(
            json(&body),
            serde_json::json!({ "kept": true, "keep_days": 90 })
        );
        assert_eq!(
            files(dir.path()),
            vec![format!("{rid}.jpg"), format!("{rid}.json")]
        );
        assert_eq!(
            std::fs::read(dir.path().join(format!("{rid}.jpg"))).unwrap(),
            photo
        );
        let rec = json(&std::fs::read_to_string(dir.path().join(format!("{rid}.json"))).unwrap());
        assert_eq!(rec["consent"], "keep_after_answer");
        assert_eq!(rec["status"], r["status"]);
        assert_eq!(rec["gps"], serde_json::json!(AT));
        assert_eq!(rec["accuracy_m"], 12.0);

        // Once only.
        let (s, _, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
        assert_eq!(s, StatusCode::GONE, "{body}");
    }

    #[tokio::test]
    async fn a_match_offers_nothing_and_cant_be_kept_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(Some(dir.path()));
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(7); // the reference wall
        let r = identify(&app, &c, &photo).await;
        assert_eq!(r["status"], "match", "{r}");
        assert!(r.get("keep_later_days").is_none(), "{r}");
        let rid = r["request_id"].as_str().unwrap();
        let (s, _, _) = send(
            &app,
            post(
                "/web/identify/keep",
                &c,
                ORIGIN,
                &photo,
                &[("request_id", rid)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::GONE);
        assert!(files(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn without_a_keep_dir_nothing_is_offered_or_kept() {
        let app = app(None);
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(99);
        let r = identify(&app, &c, &photo).await;
        assert_ne!(r["status"], "match");
        assert!(r.get("keep_later_days").is_none(), "{r}");
        let rid = r["request_id"].as_str().unwrap();
        let (s, _, _) = send(
            &app,
            post(
                "/web/identify/keep",
                &c,
                ORIGIN,
                &photo,
                &[("request_id", rid)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_api_never_offers_to_keep_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(Some(dir.path()));
        let (ct, body) = form(Some(&jpeg(99)), &[]);
        let req = Request::post("/v1/identify")
            .header(header::CONTENT_TYPE, ct)
            .header(header::AUTHORIZATION, "Bearer app-key")
            .body(Body::from(body))
            .unwrap();
        let (s, _, body) = send(&app, req).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let r = json(&body);
        assert_ne!(r["status"], "match");
        assert!(r.get("keep_later_days").is_none(), "{r}");
    }

    #[tokio::test]
    async fn keeping_is_refused_to_others_other_photos_other_sites_and_the_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(Some(dir.path()));
        let c = signed_in(&app, FRIEND).await;
        let other = signed_in(&app, CRAG).await;
        let photo = jpeg(99);
        let r = identify(&app, &c, &photo).await;
        let rid = r["request_id"].as_str().unwrap();
        let fs = [("request_id", rid)];
        let keep = |cookie: &str, origin: &str, p: &[u8]| {
            post("/web/identify/keep", cookie, origin, p, &fs)
        };

        // Another account can't keep someone else's photo.
        let (s, _, _) = send(&app, keep(&other, ORIGIN, &photo)).await;
        assert_eq!(s, StatusCode::GONE);
        // Not the photo that was identified.
        let (s, _, _) = send(&app, keep(&c, ORIGIN, &jpeg(98))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // Another site riding the cookie.
        let (s, _, _) = send(&app, keep(&c, EVIL, &photo)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        // Signed out.
        let (s, _, _) = send(&app, keep("climbid_session=nope", ORIGIN, &photo)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        // A request id that isn't one, or none.
        for fs in [&[("request_id", "../../x")][..], &[]] {
            let (s, _, _) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, fs)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
        }
        assert!(files(dir.path()).is_empty());
        // After all that, the owner still can.
        let (s, _, body) = send(&app, keep(&c, ORIGIN, &photo)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn keeping_draws_on_the_identify_allowance() {
        let dir = tempfile::tempdir().unwrap();
        let app = build(Opts {
            references: true,
            keep_dir: Some(dir.path().to_path_buf()),
            rate_per_hour: Some(1),
            ..Default::default()
        });
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(99);
        let r = identify(&app, &c, &photo).await; // 1 of the burst of 10
        let rid = r["request_id"].as_str().unwrap();
        let fs = [("request_id", rid)];
        // A loop of wrong photos uses up the rest...
        for i in 0..9 {
            let (s, _, _) =
                send(&app, post("/web/identify/keep", &c, ORIGIN, &jpeg(98), &fs)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "attempt {i}");
        }
        // ...and then even the right one waits.
        let (s, h, body) = send(&app, post("/web/identify/keep", &c, ORIGIN, &photo, &fs)).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(h.contains_key(header::RETRY_AFTER));
        assert!(files(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn an_account_with_nothing_to_keep_spends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let app = build(Opts {
            references: true,
            keep_dir: Some(dir.path().to_path_buf()),
            rate_per_hour: Some(1),
            ..Default::default()
        });
        let c = signed_in(&app, FRIEND).await;
        let fs = [("request_id", "0123456789abcdef")];
        // Turned away before the upload is read or the allowance touched.
        for _ in 0..15 {
            let (s, _, _) =
                send(&app, post("/web/identify/keep", &c, ORIGIN, &jpeg(99), &fs)).await;
            assert_eq!(s, StatusCode::GONE);
        }
        identify(&app, &c, &jpeg(99)).await;
    }

    #[tokio::test]
    async fn a_nearly_full_disk_keeps_nothing_and_the_answer_can_be_kept_later() {
        let dir = tempfile::tempdir().unwrap();
        let full = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f2 = full.clone();
        let storage = crate::storage::Storage::new(1 << 30).with_probe(move |_| {
            Ok(if f2.load(std::sync::atomic::Ordering::SeqCst) {
                0
            } else {
                u64::MAX
            })
        });
        let app = build(Opts {
            references: true,
            keep_dir: Some(dir.path().to_path_buf()),
            storage: Some(storage),
            ..Default::default()
        });
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(99);
        let r = identify(&app, &c, &photo).await;
        let rid = r["request_id"].as_str().unwrap();
        full.store(true, std::sync::atomic::Ordering::SeqCst);
        let (s, _, _) = send(
            &app,
            post(
                "/web/identify/keep",
                &c,
                ORIGIN,
                &photo,
                &[("request_id", rid)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE);
        assert!(files(dir.path()).is_empty());
        full.store(false, std::sync::atomic::Ordering::SeqCst);
        let (s, _, _) = send(
            &app,
            post(
                "/web/identify/keep",
                &c,
                ORIGIN,
                &photo,
                &[("request_id", rid)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
    }

    #[tokio::test]
    async fn super_admins_list_see_and_delete_kept_photos_and_no_one_else_can() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(Some(dir.path()));
        let c = signed_in(&app, FRIEND).await;
        let photo = jpeg(99);
        let r = identify(&app, &c, &photo).await;
        let rid = r["request_id"].as_str().unwrap().to_string();
        let (s, _, _) = send(
            &app,
            post(
                "/web/identify/keep",
                &c,
                ORIGIN,
                &photo,
                &[("request_id", &rid)],
            ),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        // A stray file in the folder isn't listed.
        std::fs::write(dir.path().join("notes.json"), "{}").unwrap();

        let perry = signed_in(&app, PERRY).await;
        let crag = signed_in(&app, CRAG).await;
        let photo_path = format!("/web/kept/{rid}/photo");
        for (who, ok) in [(&perry, true), (&crag, false), (&c, false)] {
            let want = if ok {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            let (s, _, body) = send(&app, get("/web/kept", Some(who))).await;
            assert_eq!(s, want, "{body}");
            let (s, h, _) = send(&app, get(&photo_path, Some(who))).await;
            assert_eq!(s, want);
            if ok {
                let list = json(&body);
                assert_eq!(list["keep_days"], 90);
                assert_eq!(list["more"], false);
                let photos = list["photos"].as_array().unwrap();
                assert_eq!(photos.len(), 1, "{list}");
                assert_eq!(photos[0]["id"], rid.as_str());
                assert_eq!(photos[0]["consent"], "keep_after_answer");
                assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");
                assert_eq!(h[header::CACHE_CONTROL], "private, no-store");
            }
        }
        let (s, _, _) = send(&app, get("/web/kept", None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        for bad in [
            "/web/kept/..%2F..%2Fx/photo",
            "/web/kept/0123456789abcdef/photo",
        ] {
            let (s, _, _) = send(&app, get(bad, Some(&perry))).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
        }

        let del = |cookie: &str, origin: &str| {
            Request::delete(format!("/web/kept/{rid}"))
                .header(header::COOKIE, cookie)
                .header(header::ORIGIN, origin)
                .body(Body::empty())
                .unwrap()
        };
        let (s, _, _) = send(&app, del(&crag, ORIGIN)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, _, _) = send(&app, del(&perry, EVIL)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(dir.path().join(format!("{rid}.jpg")).exists());
        let (s, _, _) = send(&app, del(&perry, ORIGIN)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(files(dir.path()), vec!["notes.json".to_string()]);
        let (s, _, _) = send(&app, del(&perry, ORIGIN)).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_kept_page_and_its_script_are_served() {
        let app = app(None);
        let (s, _, html) = send(&app, get("/kept", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert!(html.contains("/web/kept.js"));
        let (s, h, js) = send(&app, get("/web/kept.js", None)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h[header::CONTENT_TYPE], "text/javascript");
        assert!(js.contains("/web/kept"));
    }
}
