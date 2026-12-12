//! "This is wrong": climbers flag a bad identify answer, and crag admins and super
//! admins review the flags at `/reports`.
//!
//! - `POST /web/reports` (anyone signed in): what the answer was (request id,
//!   status, wall, climbs), where the phone was, what's wrong and a note.
//! - `GET /web/reports` (editors): open reports, newest first; `?all=true` adds
//!   resolved ones.
//!   A crag admin gets the ones for walls in their crags only, and can resolve or
//!   see the photo of only those.
//! - `PUT /web/reports/{id}` `{"resolved": true}` (editors): mark one done or open again.
//! - `GET /web/reports/{id}/photo` (editors): the photo, when the climber shared it.
//!
//! Privacy: a report holds the answer's details, not the photo. The photo is kept
//! only when the climber ticks "send my photo too" (`share_photo=true`), and only
//! on a server with a keep folder for opted-in photos.

use crate::serve::{ApiError, MAX_PHOTO_BYTES, Server, number};
use crate::web::{asset, not_found, page, web, web_editor, web_user};
use anyhow::Result;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use climbid_engine_store::accounts::Who;
use climbid_engine_store::reports::{NewReport, Report, Reports};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const REPORTS_HTML: &str = include_str!("../web/app/reports.html");
const REPORTS_JS: &str = include_str!("../web/app/reports.js");

pub fn routes() -> Router<Arc<Server>> {
    Router::new()
        .route("/reports", get(reports_page))
        .route(
            "/web/reports.js",
            get(|s| asset(s, "text/javascript", REPORTS_JS)),
        )
        .route("/web/reports", post(create).get(list))
        .route("/web/reports/{id}", put(resolve))
        .route("/web/reports/{id}/photo", get(photo))
}

fn store(st: &Server) -> Option<&Reports> {
    web(st)?;
    st.reports.as_deref()
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn reports_page(s: State<Arc<Server>>) -> Response {
    if store(&s).is_none() {
        return not_found();
    }
    page(s, REPORTS_HTML).await
}

#[derive(Serialize)]
struct Created {
    id: String,
    photo_kept: bool,
}

async fn create(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    mp: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = web_user(&st, &headers, true)?;
    // Shares the account's identify bucket, so a loop can't fill the table.
    let key: [u8; 32] = Sha256::digest(format!("google:{}", who.sub).as_bytes()).into();
    st.take(key, Instant::now())
        .map_err(ApiError::rate_limited)?;
    let mut mp = mp.map_err(|e| ApiError::bad_request(e.body_text()))?;
    // A report can carry a photo: held until it's written or dropped.
    let _upload = st.upload_permit().await?;
    let mut r = NewReport {
        reporter: Some(who.id),
        ..Default::default()
    };
    let mut share_photo = false;
    let mut pretend = false;
    let mut photo: Option<Vec<u8>> = None;
    while let Some(field) = mp.next_field().await.map_err(ApiError::multipart)? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "photo" {
            let bytes = field.bytes().await.map_err(ApiError::multipart)?;
            if bytes.len() > MAX_PHOTO_BYTES {
                return Err(ApiError::too_large());
            }
            photo = Some(bytes.to_vec());
            continue;
        }
        let text = field.text().await.map_err(ApiError::multipart)?;
        let t = text.trim();
        match name.as_str() {
            "request_id" => r.request_id = t.to_string(),
            "what" => r.what = t.to_string(),
            "note" => r.note = t.to_string(),
            "status" => r.status = t.to_string(),
            "area_uuid" if !t.is_empty() => r.area_uuid = Some(t.to_string()),
            "climbs" => {
                r.climbs = t
                    .split(',')
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "lat" => r.lat = Some(number("lat", t, -90.0, 90.0)?),
            "lng" => r.lng = Some(number("lng", t, -180.0, 180.0)?),
            "accuracy_m" => r.accuracy_m = Some(number("accuracy_m", t, 0.0, f64::MAX)?),
            // Only an explicit "true" shares the photo.
            "share_photo" => share_photo = t == "true",
            "pretend" => pretend = crate::web::pretend_on(t),
            _ => {} // Unknown fields are ignored, so the page can send more later.
        }
    }
    crate::web::refuse_pretend(&st, pretend)?;
    r.check().map_err(ApiError::bad_request)?;
    // Without consent the photo isn't looked at, only dropped.
    let photo = photo.filter(|_| share_photo);
    if let Some(p) = &photo
        && !(p.starts_with(&[0xFF, 0xD8, 0xFF])
            && climbid_engine_topo::photo::PhotoFacts::from_bytes(p).is_ok())
    {
        return Err(ApiError::bad_request("the photo must be a readable JPEG"));
    }
    // Nearly out of disk: the report still goes in, without its photo.
    let photo = photo.filter(|_| reports.photo_dir().is_none_or(|d| st.storage.room(d)));
    let (id, photo_kept) = reports
        .add(&r, photo.as_deref())
        .map_err(ApiError::internal)?;
    eprintln!("report {id}: {} photo={photo_kept}", r.what);
    Ok((StatusCode::CREATED, Json(Created { id, photo_kept })).into_response())
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    all: bool,
}

#[derive(Serialize)]
struct ListOut {
    reports: Vec<Report>,
}

async fn list(
    State(st): State<Arc<Server>>,
    headers: HeaderMap,
    q: Result<Query<ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    let all = q.is_ok_and(|Query(q)| q.all);
    let out = for_crags(&st, reports, &who, all).map_err(ApiError::internal)?;
    Ok(no_store(Json(ListOut { reports: out }).into_response()))
}

/// The reports for walls in `who`'s crags (resolved ones too when `all`), newest
/// first, with wall and climb names. The reports list and the daily digest.
pub fn for_crags(st: &Server, reports: &Reports, who: &Who, all: bool) -> Result<Vec<Report>> {
    let mut out = reports.list(all)?;
    // A crag admin sees the reports for their crags only.
    out.retain(|r| in_crags(st, who, r));
    let pack = st.desk.as_ref().and_then(|d| d.pack());
    // A local climb (one OpenBeta doesn't list) is named only where its line
    // is drawn: on the reference photos Identify answered from.
    let drawn: HashMap<String, String> = {
        let index = st
            .index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        index
            .references
            .iter()
            .flat_map(|r| &r.sidecar.lines)
            .map(|l| (l.climb_uuid.clone(), l.climb_name.clone()))
            .collect()
    };
    for r in &mut out {
        if let Some(pack) = &pack {
            r.area_name = r
                .area_uuid
                .as_deref()
                .and_then(|a| pack.areas.get(a))
                .map(|a| a.name.clone());
        }
        for c in &mut r.climbs {
            c.name = pack
                .as_ref()
                .and_then(|p| p.climbs.get(&c.climb_uuid))
                .map(|p| p.name.clone())
                .or_else(|| drawn.get(&c.climb_uuid).cloned());
        }
    }
    Ok(out)
}

/// Crag admins and super admins. Reads don't need our `Origin`; writes do.
fn editor(st: &Server, headers: &HeaderMap, write: bool) -> Result<Who, ApiError> {
    if write {
        return web_editor(st, headers);
    }
    let who = web_user(st, headers, false)?;
    if !who.can_edit() {
        return Err(ApiError::not_allowed());
    }
    Ok(who)
}

/// Whether report `r` is for a wall in `who`'s crags: the wall identify named,
/// else the area of a climb on it, else the formation nearest the phone. A
/// report with none of these is for super admins (and all-crag admins) only.
fn in_crags(st: &Server, who: &Who, r: &Report) -> bool {
    let Some(crags) = who.crags() else {
        return false;
    };
    let desk = st.desk.as_ref();
    let climbs: Vec<&str> = r.climbs.iter().map(|c| c.climb_uuid.as_str()).collect();
    let area = match desk {
        Some(d) => d.area_for(
            r.area_uuid.as_deref(),
            &climbs,
            r.lat.zip(r.lng).map(|(a, b)| [a, b]),
        ),
        None => r.area_uuid.clone(),
    };
    crags.allows(desk.and_then(|d| d.pack()).as_deref(), area.as_deref())
}

/// Report `id`, if it is for `who`'s crags.
fn report_for(st: &Server, reports: &Reports, who: &Who, id: &str) -> Result<Report, ApiError> {
    let r = reports
        .get(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("no such report"))?;
    if !in_crags(st, who, &r) {
        return Err(ApiError::forbidden(
            "this report is for a wall outside your crags",
        ));
    }
    Ok(r)
}

#[derive(Deserialize)]
struct Resolve {
    resolved: bool,
}

async fn resolve(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Resolve>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = web_editor(&st, &headers)?;
    let Json(Resolve { resolved }) =
        body.map_err(|_| ApiError::bad_request("send {\"resolved\": true | false}"))?;
    report_for(&st, reports, &who, &id)?;
    if !reports
        .resolve(&id, who.id, resolved)
        .map_err(ApiError::internal)?
    {
        return Err(ApiError::not_found("no such report"));
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn photo(
    State(st): State<Arc<Server>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let Some(reports) = store(&st) else {
        return Ok(not_found());
    };
    let who = editor(&st, &headers, false)?;
    report_for(&st, reports, &who, &id)?;
    let bytes = reports
        .photo(&id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found("this report has no photo"))?;
    let mut r = bytes.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(r)
}
