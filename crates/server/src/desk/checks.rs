//! Lines checked at the crag.

use super::origins::CheckOut;
use super::{Actor, ApiError, Scope, Shared, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::StatusCode;
use climbid_engine_topo::folder;
use climbid_engine_topo::store::{Check, line_hash};
use serde::Deserialize;

// ---- Lines checked at the crag ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckIn {
    /// `YYYY-MM-DD`: the day, on the checker's own phone, they stood at the base.
    checked_on: String,
}

/// Whether `d` is a real `YYYY-MM-DD` day from 2020 on.
fn is_day(d: &str) -> bool {
    let b = d.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let t = &d[r];
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())
            .flatten()
    };
    let (Some(y), Some(m), Some(day)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    y >= 2020 && (1..=days).contains(&day)
}

/// Checks a `checked_on` day: real, from 2020, and no later than tomorrow in
/// UTC (a phone east of UTC is already a day ahead).
pub fn check_day(d: &str, now_secs: i64) -> Result<(), String> {
    if !is_day(d) {
        return Err("checked_on must be a real day, YYYY-MM-DD, from 2020 on".into());
    }
    let tomorrow = folder::rfc3339(now_secs + 86_400);
    if d > &tomorrow[..10] {
        return Err("checked_on can't be in the future".into());
    }
    Ok(())
}

/// Marks photo `id`'s saved line for `climb` as checked standing at the crag on
/// `checked_on`, replacing an earlier check. The line must be saved with two
/// points or more; the check is of the line as it is now.
pub(super) async fn put_check(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath((id, climb)): UrlPath<(String, String)>,
    body: String,
) -> Result<Json<CheckOut>, ApiError> {
    let input: CheckIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    check_day(&input.checked_on, climbid_engine_store::clock::now_unix())
        .map_err(ApiError::unprocessable)?;
    st.entry_in(&id, &crags(scope))?;
    let by = actor.map(|Extension(Actor(who))| who);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        // No save can change the line between reading it and recording the check.
        let _edit = st2.lock_edits();
        let sidecar = st2.read_sidecar(&id).map_err(ApiError::internal)?;
        let line = sidecar
            .as_ref()
            .and_then(|s| {
                s.lines
                    .iter()
                    .find(|l| l.climb_uuid == climb && l.points.len() >= 2)
            })
            .ok_or_else(|| {
                ApiError::not_found(format!("{id} has no saved line for {climb}; save it first"))
            })?;
        let check = Check {
            photo_id: id.clone(),
            climb_uuid: climb.clone(),
            checked_on: input.checked_on,
            by,
            line_hash: line_hash(line),
            at: folder::now_rfc3339(),
        };
        st2.store.set_check(&check).map_err(ApiError::internal)?;
        Ok(Json(CheckOut::of(&check, line)))
    })
    .await
    .map_err(ApiError::internal)?
}

/// Takes the check off photo `id`'s line for `climb` (checked by mistake).
pub(super) async fn delete_check(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath((id, climb)): UrlPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let st2 = st.clone();
    let had = tokio::task::spawn_blocking(move || st2.store.clear_check(&id, &climb))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)?;
    Ok(if had {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_day_accepts_real_days_up_to_tomorrow() {
        // 2026-12-08T20:00:00Z
        let now = 1_796_760_000;
        assert_eq!(&folder::rfc3339(now)[..10], "2026-12-08");
        assert!(check_day("2026-12-08", now).is_ok());
        assert!(check_day("2026-12-09", now).is_ok());
        assert!(check_day("2026-12-10", now).is_err());
        assert!(check_day("2100-02-29", now).is_err(), "not a leap year");
        assert!(check_day("2000-02-29", now).is_err(), "before 2020");
        assert!(check_day("2024-02-29", now).is_ok());
        assert!(check_day("2026-1-08", now).is_err());
        assert!(check_day("2026-+1-08", now).is_err());
        assert!(check_day("", now).is_err());
    }
}
