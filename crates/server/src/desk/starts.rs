//! A photo's named starts.

use super::{ApiError, Scope, Shared, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::StatusCode;
use climbid_engine_topo::format::Line;
use climbid_engine_topo::validate::Issue;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The most climb starts one photo takes in one request: as many climbs as
/// a capture may tag.
pub const MAX_STARTS: usize = climbid_engine_store::capture::MAX_TARGETS;
/// A climb name's length limit, as for capture tags.
pub const MAX_START_NAME: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartsIn {
    starts: Vec<StartIn>,
}

/// Where one climb starts on the photo, tapped on the capture page.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartIn {
    climb_uuid: String,
    climb_name: String,
    /// `[x, y]` as fractions of the upright photo, like every line point.
    at: [f64; 2],
}

#[derive(Serialize, Debug)]
pub(super) struct StartsOut {
    id: String,
    /// True when this wrote a new version; false when the photo already had
    /// exactly these starts (a retry).
    saved: bool,
    /// Climbs whose start is now on the photo.
    placed: Vec<String>,
    /// Climbs already drawn on the photo: their line is kept as it is.
    kept: Vec<String>,
    /// Why the server refused, or its warnings.
    issues: Vec<Issue>,
}

/// Puts where climbs start on a photo, tapped on the capture page right after
/// the shot, as start-only lines (one point each, `docs/annotation-format.md`).
/// A climb with no line gets a start; a start-only line moves to the new
/// point; a drawn line is never touched. Other lines stay as they are, and
/// sending the same starts again changes nothing. Starts don't spread to other
/// photos and aren't matched: only drawn lines are.
pub(super) async fn put_starts(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<(StatusCode, Json<StartsOut>), ApiError> {
    let input: StartsIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let mut starts = input.starts;
    if starts.len() > MAX_STARTS {
        return Err(ApiError::unprocessable(format!(
            "at most {MAX_STARTS} starts per photo"
        )));
    }
    let mut seen = HashSet::new();
    for s in &mut starts {
        s.climb_name = s
            .climb_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if s.climb_name.is_empty() || s.climb_name.chars().count() > MAX_START_NAME {
            return Err(ApiError::unprocessable(format!(
                "each start needs a climb name of 1 to {MAX_START_NAME} characters"
            )));
        }
        if !seen.insert(s.climb_uuid.clone()) {
            return Err(ApiError::unprocessable(format!(
                "{} has two starts; a climb starts in one place",
                s.climb_name
            )));
        }
    }
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let id2 = id.clone();
    let (placed, kept, saved) = tokio::task::spawn_blocking(move || {
        let mut placed = Vec::new();
        let mut kept = Vec::new();
        let pack = st2.pack();
        let boulder = |climb: &str| {
            pack.as_deref()
                .and_then(|p| p.climbs.get(climb))
                .is_some_and(|c| c.boulder)
        };
        let saved = st2.update_lines(&id2, |current| {
            let before = current.map_or_default(|s| s.lines.clone());
            let mut lines = before.clone();
            for s in &starts {
                match lines.iter_mut().find(|l| l.climb_uuid == s.climb_uuid) {
                    Some(l) if l.is_drawn() => kept.push(s.climb_uuid.clone()),
                    Some(l) => {
                        l.points = vec![s.at];
                        placed.push(s.climb_uuid.clone());
                    }
                    // A boulder problem's start, tapped at the crag, is its whole
                    // pin; a route's is where its line will start.
                    None if boulder(&s.climb_uuid) => {
                        lines.push(Line::pin(&s.climb_uuid, &s.climb_name, s.at));
                        placed.push(s.climb_uuid.clone());
                    }
                    None => {
                        lines.push(Line::start_only(&s.climb_uuid, &s.climb_name, s.at));
                        placed.push(s.climb_uuid.clone());
                    }
                }
            }
            (lines != before).then_some(lines)
        });
        (placed, kept, saved)
    })
    .await
    .map_err(ApiError::internal)?;
    let out = |saved, issues| StartsOut {
        id: id.clone(),
        saved,
        placed: placed.clone(),
        kept: kept.clone(),
        issues,
    };
    match saved.map_err(ApiError::internal)? {
        None => Ok((StatusCode::OK, Json(out(false, vec![])))),
        Some(Ok(issues)) => Ok((StatusCode::OK, Json(out(true, issues)))),
        Some(Err(issues)) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(StartsOut {
                placed: vec![],
                kept: vec![],
                ..out(false, issues)
            }),
        )),
    }
}
