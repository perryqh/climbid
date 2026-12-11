//! Carrying lines from one photo to another, and confirming guessed lines.

use super::{Actor, ApiError, Scope, Shared, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::StatusCode;
use climbid_engine_topo::folder;
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::store::Origin;
use climbid_engine_topo::validate::Level;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct PickIn {
    from: [f64; 2],
    to: [f64; 2],
}

#[derive(Deserialize)]
struct CarryIn {
    /// The photo to carry lines from.
    from: String,
    /// Matching spots, as fractions of each photo shown upright.
    picks: Vec<PickIn>,
    /// Only these climbs; every drawn line on `from` when absent.
    #[serde(default)]
    climbs: Option<Vec<String>>,
}

#[derive(Serialize, Debug)]
pub(super) struct CarryOut {
    /// Climbs now on the photo as guesses.
    carried: Vec<String>,
    /// Climbs that would land (mostly) off the photo.
    unplaced: Vec<String>,
    /// Climbs the photo has a line for already, left as they are.
    skipped: Vec<String>,
}

/// Carries lines from photo `from` onto photo `id` by matching spots a person
/// tapped on both, for when the matcher can't pair them. The lines arrive as
/// guesses (dotted, they don't spread until checked), only for climbs `id`
/// doesn't have a line for yet.
pub(super) async fn carry_lines(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<CarryOut>, ApiError> {
    use climbid_engine_matcher::canonical::{Carried, carry_by_picks};
    let input: CarryIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    if input.from == id {
        return Err(ApiError::unprocessable(
            "pick another photo to carry lines from",
        ));
    }
    let crags = crags(scope);
    st.entry_in(&id, &crags)?;
    st.entry_in(&input.from, &crags)?;
    let by = actor.map(|Extension(Actor(who))| who);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let from = input.from;
        let source = st2.read_sidecar(&from).map_err(ApiError::internal)?;
        let drawn: Vec<&climbid_engine_topo::format::Line> = source
            .iter()
            .flat_map(|s| s.lines.iter())
            .filter(|l| l.points.len() >= 2)
            .collect();
        if drawn.is_empty() {
            return Err(ApiError::unprocessable(format!(
                "{from} has no lines to carry"
            )));
        }
        let lines: Vec<&climbid_engine_topo::format::Line> = match &input.climbs {
            None => drawn,
            Some(want) => {
                if let Some(c) = want
                    .iter()
                    .find(|c| !drawn.iter().any(|l| &l.climb_uuid == *c))
                {
                    return Err(ApiError::unprocessable(format!(
                        "{from} has no line for {c}"
                    )));
                }
                drawn
                    .into_iter()
                    .filter(|l| want.contains(&l.climb_uuid))
                    .collect()
            }
        };
        let size = |s: &Sidecar| (f64::from(s.photo.width), f64::from(s.photo.height));
        let from_size = source.as_ref().map(size).expect("has lines");
        // A held-out test photo (the gold set) keeps only lines a person drew on it.
        if st2
            .photo_hash_and_details(&id)
            .is_some_and(|(_, p)| p.role != climbid_engine_topo::format::Role::Reference)
        {
            return Err(ApiError::unprocessable(format!(
                "{id} is a test photo; draw its lines by hand so they can score Identify"
            )));
        }
        let target = st2.entry(&id)?;
        let facts = st2.facts(&target)?;
        let to_size = (f64::from(facts.width), f64::from(facts.height));
        let picks: Vec<([f64; 2], [f64; 2])> = input.picks.iter().map(|p| (p.from, p.to)).collect();
        let carried = carry_by_picks(&lines, from_size, to_size, &picks)
            .map_err(|e| ApiError::unprocessable(e.to_string()))?;
        let mut out = CarryOut {
            carried: vec![],
            unplaced: vec![],
            skipped: vec![],
        };
        let saved = st2
            .update_lines(&id, |current| {
                let mut keep: Vec<climbid_engine_topo::format::Line> =
                    current.map_or_default(|s| {
                        s.lines
                            .iter()
                            .filter(|l| l.points.len() >= 2)
                            .cloned()
                            .collect()
                    });
                for (src, c) in lines.iter().zip(&carried) {
                    let uuid = src.climb_uuid.clone();
                    if keep.iter().any(|l| l.climb_uuid == uuid) {
                        out.skipped.push(uuid);
                        continue;
                    }
                    match c {
                        Carried::Redrawn(l) => {
                            keep.push(l.clone());
                            out.carried.push(uuid);
                        }
                        Carried::Unplaced => out.unplaced.push(uuid),
                    }
                }
                (!out.carried.is_empty()).then_some(keep)
            })
            .map_err(ApiError::internal)?;
        match saved {
            None | Some(Ok(_)) => {}
            Some(Err(issues)) => {
                return Err(ApiError::unprocessable(
                    issues
                        .iter()
                        .filter(|i| i.level == Level::Error)
                        .map(|i| format!("{}: {}", i.at, i.message))
                        .collect::<Vec<_>>()
                        .join("; "),
                ));
            }
        }
        let at = folder::now_rfc3339();
        st2.record_origins(
            &out.carried
                .iter()
                .map(|c| Origin {
                    photo_id: id.clone(),
                    climb_uuid: c.clone(),
                    kind: "guess".into(),
                    from_photo: Some(from.clone()),
                    by: by.clone(),
                    approved_by: None,
                    at: at.clone(),
                    seq: 0,
                    method: Some("manual_aligned".into()),
                })
                .collect::<Vec<_>>(),
        );
        Ok(Json(out))
    })
    .await
    .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
struct ConfirmIn {
    climbs: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct ConfirmOut {
    confirmed: Vec<String>,
}

/// At most this many climbs in one confirm.
const MAX_CONFIRM: usize = 200;

/// Marks guessed lines on a photo as right, as they are: from now on they count
/// like lines drawn here, so they spread to the wall's other photos (as a desk
/// save of a moved line does). Every climb must have a guessed line on the
/// photo; otherwise nothing is confirmed.
pub(super) async fn confirm_guesses(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<ConfirmOut>, ApiError> {
    let input: ConfirmIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let mut climbs = input.climbs;
    climbs.sort();
    climbs.dedup();
    if climbs.is_empty() || climbs.len() > MAX_CONFIRM {
        return Err(ApiError::unprocessable(format!(
            "climbs: give 1 to {MAX_CONFIRM} climbs"
        )));
    }
    st.entry_in(&id, &crags(scope))?;
    let by = actor.map(|Extension(Actor(who))| who);
    let (st2, id2) = (st.clone(), id.clone());
    let confirmed = tokio::task::spawn_blocking(move || {
        // No save can slip in between checking the guesses and confirming them.
        let _edit = st2.lock_edits();
        let sidecar = st2.read_sidecar(&id2).map_err(ApiError::internal)?;
        let guessed = st2.guessed_climbs(&id2);
        for c in &climbs {
            let drawn = sidecar.as_ref().is_some_and(|s| {
                s.lines
                    .iter()
                    .any(|l| &l.climb_uuid == c && l.points.len() >= 2)
            });
            if !drawn {
                return Err(ApiError::not_found(format!(
                    "{id2} has no saved line for {c}"
                )));
            }
            if !guessed.contains(c) {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("{c} on {id2} isn't a guess; it counts already"),
                ));
            }
        }
        let at = folder::now_rfc3339();
        // Unlike a save's origins, this is the whole change: a failure is an error.
        st2.store
            .set_origins(
                &climbs
                    .iter()
                    .map(|c| Origin {
                        photo_id: id2.clone(),
                        climb_uuid: c.clone(),
                        kind: "confirmed".into(),
                        from_photo: None,
                        by: by.clone(),
                        approved_by: None,
                        at: at.clone(),
                        seq: 0,
                        // Confirming doesn't move the line: it keeps the method it was made by.
                        method: None,
                    })
                    .collect::<Vec<_>>(),
            )
            .map_err(ApiError::internal)?;
        Ok(climbs)
    })
    .await
    .map_err(ApiError::internal)??;
    let hook = st
        .on_edit
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(hook) = hook {
        hook(id, confirmed.clone());
    }
    Ok(Json(ConfirmOut { confirmed }))
}
