//! A photo's earlier versions.

use super::{ApiError, Scope, Shared, State, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use climbid_engine_topo::format::Sidecar;
use serde::Serialize;

/// How many earlier versions the desk's history panel lists.
pub const HISTORY_SHOWN: usize = 30;

/// One earlier version of a photo's lines, for the history panel.
#[derive(Serialize, Debug)]
struct EarlierOut {
    seq: i64,
    /// When this version was saved (its own `updated_at`).
    saved_at: String,
    /// When a newer save replaced it.
    replaced_at: String,
    lines: Vec<climbid_engine_topo::format::Line>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rock_mask: Option<Vec<climbid_engine_topo::format::Pt>>,
}

#[derive(Serialize, Debug)]
struct HistoryOut {
    /// Newest first. The current version isn't here: the desk already shows it.
    versions: Vec<EarlierOut>,
    /// Older versions exist beyond these.
    more: bool,
}

impl State {
    /// Photo `id`'s newest earlier versions. One that no longer reads (from a
    /// format before this one) is left out rather than failing the list.
    fn history_of(&self, id: &str) -> Result<HistoryOut> {
        let (rows, more) = self.store.recent_history(id, HISTORY_SHOWN)?;
        let versions = rows
            .into_iter()
            .filter_map(|e| {
                let s = Sidecar::from_json(&e.json).ok()?;
                Some(EarlierOut {
                    seq: e.seq,
                    saved_at: s.updated_at,
                    replaced_at: e.replaced_at,
                    lines: s.lines,
                    rock_mask: s.rock_mask,
                })
            })
            .collect();
        Ok(HistoryOut { versions, more })
    }
}

/// Earlier versions of a photo's lines. Restoring one is an ordinary save from
/// the page, so it is checked, kept in history and spread like any other.
pub(super) async fn photo_history(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || st2.history_of(&id))
        .await
        .map_err(ApiError::internal)?
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    let mut r = Json(out).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}
