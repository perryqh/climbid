//! Pre-filled lines: a reference photo added with no lines (a capture) is
//! identified against the other reference photos, like a climber's photo, and
//! every matching photo's lines are carried onto it as guesses. A guess is drawn
//! on the desk like any line, but it never spreads to other photos and is never
//! carried onto another new photo until someone moves it or confirms it.

use crate::serve::Server;
use climbid_engine_matcher::canonical::{Guess, guesses};
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_topo::folder;
use climbid_engine_topo::format::{Line, Role};
use climbid_engine_topo::store::Origin;
use climbid_engine_topo::validate::Level;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Pre-fills photo `id` in a background slot, after any waiting identify: one
/// identify's worth of work. Returns the guesses saved on it (none when it
/// matched nothing, or got lines some other way first).
pub async fn prefill(st: Arc<Server>, id: String) -> Vec<Guess> {
    let Some(permit) = st.slots.background().await else {
        return vec![];
    };
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        prefill_now(&st2, &id)
    })
    .await;
    match out {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            eprintln!("pre-fill: {e:#}");
            vec![]
        }
        Err(e) => {
            eprintln!("pre-fill: {e}");
            vec![]
        }
    }
}

fn drawn(l: &Line) -> bool {
    l.points.len() >= 2
}

fn prefill_now(st: &Server, id: &str) -> anyhow::Result<Vec<Guess>> {
    let (Some(desk), Some(cache)) = (st.desk.as_ref(), st.cache.as_ref()) else {
        return Ok(vec![]);
    };
    // Someone drew on it already (or it's gone): nothing to guess.
    if desk.sidecar(id).is_some_and(|s| s.lines.iter().any(drawn)) {
        return Ok(vec![]);
    }
    let (Some(path), Some((sha, photo))) = (desk.photo_path(id), desk.photo_hash_and_details(id))
    else {
        return Ok(vec![]);
    };
    // Only reference photos: nothing carried may land on a held-out test photo
    // (the gold set), which has to keep only lines a person drew.
    if photo.role != Role::Reference {
        return Ok(vec![]);
    }
    let gps = photo.gps;
    // Cached by hash, so the index reuses these features once the photo has lines.
    let query = Extracted::cached(&path, &sha, cache)?;
    // Another photo's unchecked guesses aren't carried on: a guess of a guess.
    let guessed: RefCell<HashMap<String, HashSet<String>>> = RefCell::default();
    let use_line = |r: &climbid_engine_matcher::identify::Reference, l: &Line| {
        let mut g = guessed.borrow_mut();
        let set = g
            .entry(r.id.clone())
            .or_insert_with(|| desk.guessed_climbs(&r.id));
        !set.contains(&l.climb_uuid)
    };
    let found = {
        let ix = st
            .index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guesses(&ix, &query, gps, &[id], st.radius_m, &st.params, &use_line)
    };
    if found.is_empty() {
        return Ok(vec![]);
    }
    // A line the checks refuse (a climb gone from the pack, say) is dropped and
    // the rest saved: tried again without the lines the errors point at.
    let mut found = found;
    let saved = loop {
        let result = desk.update_lines(id, |current| {
            // Drawn on the desk while we were matching: theirs wins, untouched.
            if current.is_some_and(|s| s.lines.iter().any(drawn)) {
                return None;
            }
            // Nothing drawn means nothing worth keeping: a line with under two
            // points wouldn't pass the checks.
            Some(found.iter().map(|g| g.line.clone()).collect())
        });
        match result {
            Ok(Some(Ok(_))) => break found,
            Ok(None) => return Ok(vec![]),
            Ok(Some(Err(issues))) => {
                let bad: HashSet<usize> = issues
                    .iter()
                    .filter(|i| i.level == Level::Error)
                    .filter_map(|i| {
                        let rest = i.at.strip_prefix("lines[")?;
                        rest[..rest.find(']')?].parse().ok()
                    })
                    .collect();
                let before = found.len();
                found = found
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| !bad.contains(i))
                    .map(|(_, g)| g)
                    .collect();
                if bad.is_empty() || found.len() == before || found.is_empty() {
                    anyhow::bail!("{id}: guessed lines refused: {issues:?}");
                }
            }
            Err(e) => anyhow::bail!("{id}: {e}"),
        }
    };
    let at = folder::now_rfc3339();
    desk.record_origins(
        &saved
            .iter()
            .map(|g| Origin {
                photo_id: id.to_string(),
                climb_uuid: g.line.climb_uuid.clone(),
                kind: "guess".into(),
                from_photo: Some(g.from.clone()),
                by: None,
                approved_by: None,
                at: at.clone(),
                seq: 0,
                method: Some("guess".into()),
            })
            .collect::<Vec<_>>(),
    );
    eprintln!("pre-fill: {id} got {} guessed lines", saved.len());
    Ok(saved)
}
