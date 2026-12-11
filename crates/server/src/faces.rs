//! Faces: annotate one face of a rock once and carry its lines to other angles
//! (docs/faces.md).
//!
//! A face has a key photo, taken head-on and drawn by hand, and angles: other
//! photos of the same face. When the key is saved, or an angle is added, the
//! key's lines are carried onto every angle by the matcher, as guesses to check
//! ("All look right" on the desk). A line fixed by hand on an angle is pinned:
//! later carries leave it alone, and it never spreads anywhere.
//!
//! The desk half (listing and changing faces) works on the desk's state alone;
//! carrying needs the server's feature cache and runs in a background slot,
//! started through the desk's face hook.

use crate::desk::{Actor, ApiError, Scope, State, crags};
use crate::serve::Server;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::{Extension, Json};
use climbid_engine_matcher::canonical::{Carried, carry};
use climbid_engine_matcher::matcher::Extracted;
use climbid_engine_topo::folder;
use climbid_engine_topo::format::{Line, Role};
use climbid_engine_topo::store::{Face, FaceError, Origin};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// Origin kinds of an angle's line that came from its key and nobody has
/// changed since: the next carry may replace them. Any other line is pinned.
pub const FROM_KEY: [&str; 2] = ["guess", "confirmed"];

/// Asks the server to carry face `face`'s key lines onto its angles: only the
/// climbs listed (None: all of them), and with `replace_drawn`, over lines
/// drawn by hand on the angles too.
pub type FaceHook = Arc<dyn Fn(String, Option<Vec<String>>, bool) + Send + Sync>;

// ---- What the desk lists ----

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct AngleOut {
    pub photo: String,
    /// Lines carried from the key, not checked yet.
    pub carried: Vec<String>,
    /// Lines carried from the key that someone marked right.
    pub checked: Vec<String>,
    /// Lines drawn or fixed by hand on this photo: carries leave them alone.
    pub pinned: Vec<String>,
    /// The key's climbs this photo has no line for: carrying couldn't place
    /// them, or hasn't run yet.
    pub to_draw: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct KeyClimb {
    pub climb_uuid: String,
    pub climb_name: String,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct FaceOut {
    pub id: String,
    pub name: String,
    pub key_photo: String,
    /// The key's drawn climbs, in the order saved.
    pub key_climbs: Vec<KeyClimb>,
    pub angles: Vec<AngleOut>,
    pub created_at: String,
}

#[derive(Serialize)]
pub struct FacesOut {
    pub faces: Vec<FaceOut>,
}

fn drawn(l: &Line) -> bool {
    l.points.len() >= 2
}

/// How face `f` looks on the desk for someone who can edit `crags`. None when
/// its key is deleted or outside their crags; angles outside them are left out.
fn face_out(
    st: &State,
    f: &Face,
    crags: &climbid_engine_store::accounts::Crags,
) -> Option<FaceOut> {
    if st.is_deleted(&f.key_photo) || st.entry_in(&f.key_photo, crags).is_err() {
        return None;
    }
    let key_climbs: Vec<KeyClimb> = st.sidecar(&f.key_photo).map_or_default(|s| {
        s.lines
            .iter()
            .filter(|l| drawn(l))
            .map(|l| KeyClimb {
                climb_uuid: l.climb_uuid.clone(),
                climb_name: l.climb_name.clone(),
            })
            .collect()
    });
    let uuids: Vec<String> = key_climbs.iter().map(|k| k.climb_uuid.clone()).collect();
    let angles = f
        .angles
        .iter()
        .filter(|a| !st.is_deleted(a) && st.entry_in(a, crags).is_ok())
        .map(|a| angle_out(st, a, &uuids))
        .collect();
    Some(FaceOut {
        id: f.id.clone(),
        name: f.name.clone(),
        key_photo: f.key_photo.clone(),
        key_climbs,
        angles,
        created_at: f.created_at.clone(),
    })
}

fn angle_out(st: &State, photo: &str, key_climbs: &[String]) -> AngleOut {
    let kinds: BTreeMap<String, String> = st
        .store()
        .origins_of_photo(photo)
        .unwrap_or_default()
        .into_iter()
        .map(|o| (o.climb_uuid, o.kind))
        .collect();
    let mut out = AngleOut {
        photo: photo.to_string(),
        carried: vec![],
        checked: vec![],
        pinned: vec![],
        to_draw: vec![],
    };
    let lines: Vec<Line> = st
        .sidecar(photo)
        .map_or_default(|s| s.lines.into_iter().filter(drawn).collect());
    for l in &lines {
        let c = l.climb_uuid.clone();
        match kinds.get(&c).map(String::as_str) {
            Some("guess") => out.carried.push(c),
            Some("confirmed") => out.checked.push(c),
            _ => out.pinned.push(c),
        }
    }
    out.to_draw = key_climbs
        .iter()
        .filter(|c| !lines.iter().any(|l| &l.climb_uuid == *c))
        .cloned()
        .collect();
    out
}

pub async fn list_faces(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
) -> Result<Json<FacesOut>, ApiError> {
    let crags = crags(scope);
    let st2 = st.clone();
    let faces = tokio::task::spawn_blocking(move || {
        let all = st2.store().faces().map_err(ApiError::internal)?;
        Ok::<_, ApiError>(
            all.iter()
                .filter_map(|f| face_out(&st2, f, &crags))
                .collect(),
        )
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(FacesOut { faces }))
}

// ---- Changing faces ----

fn refused(e: &FaceError) -> ApiError {
    match e {
        FaceError::NoFace => ApiError::not_found(e.to_string()),
        FaceError::KeyOfAnother(_) | FaceError::KeyIsAngle => ApiError::conflict(e.to_string()),
        FaceError::Name => ApiError::unprocessable(e.to_string()),
    }
}

/// The id a new face gets: from its first key photo, so a retried create is
/// the same face. It stays when the key changes later.
pub fn face_id(key: &str) -> String {
    format!("face-{key}")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateIn {
    key_photo: String,
    #[serde(default)]
    name: String,
}

pub async fn create_face(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    body: String,
) -> Result<Json<FaceOut>, ApiError> {
    let input: CreateIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let crags = crags(scope);
    st.entry_in(&input.key_photo, &crags)?;
    test_photo_refused(&st, &input.key_photo)?;
    let by = actor.map(|Extension(Actor(who))| who.id);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let id = face_id(&input.key_photo);
        let f = st2
            .store()
            .create_face(&id, &input.key_photo, &input.name, by)
            .map_err(ApiError::internal)?
            .map_err(|e| refused(&e))?;
        face_out(&st2, &f, &crags).ok_or_else(|| ApiError::internal("face not visible"))
    })
    .await
    .map_err(ApiError::internal)?
    .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateIn {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    key_photo: Option<String>,
}

/// The face, if `crags` may change it: its key photo must be theirs.
fn face_in(
    st: &State,
    id: &str,
    crags: &climbid_engine_store::accounts::Crags,
) -> Result<Face, ApiError> {
    let f = st
        .store()
        .face(id)
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::not_found(format!("no face {id}")))?;
    st.entry_in(&f.key_photo, crags)?;
    Ok(f)
}

/// Held-out test photos (the gold set) keep only lines a person drew, so they
/// never join a face.
fn test_photo_refused(st: &State, photo: &str) -> Result<(), ApiError> {
    if st
        .photo_hash_and_details(photo)
        .is_some_and(|(_, p)| p.role != Role::Reference)
    {
        return Err(ApiError::unprocessable(format!(
            "{photo} is a test photo; it keeps only lines drawn by hand, so it can't join a face"
        )));
    }
    Ok(())
}

pub async fn update_face(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<FaceOut>, ApiError> {
    let input: UpdateIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let crags = crags(scope);
    face_in(&st, &id, &crags)?;
    if let Some(k) = &input.key_photo {
        st.entry_in(k, &crags)?;
        test_photo_refused(&st, k)?;
    }
    let (st2, id2) = (st.clone(), id.clone());
    let new_key = input.key_photo.is_some();
    let f = tokio::task::spawn_blocking(move || {
        let store = st2.store();
        if let Some(n) = &input.name {
            store
                .rename_face(&id2, n)
                .map_err(ApiError::internal)?
                .map_err(|e| refused(&e))?;
        }
        if let Some(k) = &input.key_photo {
            store
                .set_face_key(&id2, k)
                .map_err(ApiError::internal)?
                .map_err(|e| refused(&e))?;
        }
        let f = face_in(&st2, &id2, &crags)?;
        face_out(&st2, &f, &crags).ok_or_else(|| ApiError::internal("face not visible"))
    })
    .await
    .map_err(ApiError::internal)??;
    // A new key: its lines are the face's now.
    if new_key {
        st.face_changed(&id, None, false);
    }
    Ok(Json(f))
}

pub async fn delete_face(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    face_in(&st, &id, &crags(scope))?;
    let gone = st.store().delete_face(&id).map_err(ApiError::internal)?;
    Ok(Json(serde_json::json!({ "deleted": gone })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AngleIn {
    photo: String,
    /// Carry the key's lines over lines drawn by hand on this photo too: for a
    /// photo drawn before faces, whose hand lines should give way to the key's.
    #[serde(default)]
    replace_drawn: bool,
}

pub async fn add_angle(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<FaceOut>, ApiError> {
    let input: AngleIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    let crags = crags(scope);
    face_in(&st, &id, &crags)?;
    st.entry_in(&input.photo, &crags)?;
    test_photo_refused(&st, &input.photo)?;
    st.store()
        .add_face_angle(&id, &input.photo)
        .map_err(ApiError::internal)?
        .map_err(|e| refused(&e))?;
    st.face_changed(&id, None, input.replace_drawn);
    let f = face_in(&st, &id, &crags)?;
    face_out(&st, &f, &crags)
        .ok_or_else(|| ApiError::internal("face not visible"))
        .map(Json)
}

pub async fn remove_angle(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath((id, photo)): UrlPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    face_in(&st, &id, &crags(scope))?;
    let removed = st
        .store()
        .remove_face_angle(&id, &photo)
        .map_err(ApiError::internal)?;
    Ok(Json(serde_json::json!({ "removed": removed })))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RecarryIn {
    #[serde(default)]
    replace_drawn: bool,
}

/// Carries the key's lines onto every angle again (in the background).
pub async fn recarry_face(
    AxState(st): AxState<Arc<State>>,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
    body: String,
) -> Result<Json<serde_json::Value>, ApiError> {
    let input: RecarryIn = if body.trim().is_empty() {
        RecarryIn::default()
    } else {
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?
    };
    face_in(&st, &id, &crags(scope))?;
    let started = st.face_changed(&id, None, input.replace_drawn);
    Ok(Json(serde_json::json!({ "started": started })))
}

// ---- Carrying ----

/// What one carry did on one angle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recarried {
    pub photo: String,
    /// Climbs drawn (or redrawn) from the key, as guesses.
    pub carried: Vec<String>,
    /// Climbs the matcher couldn't place on this photo.
    pub unplaced: Vec<String>,
    /// Climbs left alone because they were drawn by hand here.
    pub pinned: Vec<String>,
    /// Climbs taken off because the key no longer has them.
    pub removed: Vec<String>,
}

/// Carries face `face`'s key lines onto its angles in a background slot.
/// `only`: just these climbs (the ones a key save changed; a climb gone from
/// the key is taken off the angles). Returns what happened on each angle.
pub async fn recarry(
    st: Arc<Server>,
    face: String,
    only: Option<Vec<String>>,
    replace_drawn: bool,
) -> Vec<Recarried> {
    let Some(permit) = st.slots.background().await else {
        return vec![];
    };
    let st2 = st.clone();
    let out = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        recarry_now(&st2, &face, only.as_deref(), replace_drawn)
    })
    .await;
    match out {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            eprintln!("faces: {e:#}");
            vec![]
        }
        Err(e) => {
            eprintln!("faces: {e}");
            vec![]
        }
    }
}

/// Features of photo `id`, from the cache when they're there.
fn features(st: &Server, id: &str) -> anyhow::Result<Option<(Extracted, Role)>> {
    let (Some(desk), Some(cache)) = (st.desk.as_ref(), st.cache.as_ref()) else {
        return Ok(None);
    };
    let (Some(path), Some((sha, photo))) = (desk.photo_path(id), desk.photo_hash_and_details(id))
    else {
        return Ok(None);
    };
    Ok(Some((Extracted::cached(&path, &sha, cache)?, photo.role)))
}

fn recarry_now(
    st: &Server,
    face: &str,
    only: Option<&[String]>,
    replace_drawn: bool,
) -> anyhow::Result<Vec<Recarried>> {
    let Some(desk) = st.desk.as_ref() else {
        return Ok(vec![]);
    };
    let Some(f) = desk.store().face(face)? else {
        return Ok(vec![]);
    };
    let key = f.key_photo.clone();
    if desk.is_deleted(&key) {
        return Ok(vec![]);
    }
    let key_lines: Vec<Line> = desk
        .sidecar(&key)
        .map_or_default(|s| s.lines.into_iter().filter(drawn).collect());
    let wanted = |c: &str| only.is_none_or(|o| o.iter().any(|x| x == c));
    let to_carry: Vec<&Line> = key_lines.iter().filter(|l| wanted(&l.climb_uuid)).collect();
    // Climbs a key save took off: they come off the angles too.
    let gone: Vec<String> = only
        .unwrap_or_default()
        .iter()
        .filter(|c| !key_lines.iter().any(|l| &l.climb_uuid == *c))
        .cloned()
        .collect();
    if to_carry.is_empty() && gone.is_empty() {
        return Ok(vec![]);
    }
    let key_feat = if to_carry.is_empty() {
        None
    } else {
        match features(st, &key)? {
            Some((f, _)) => Some(f),
            None => return Ok(vec![]),
        }
    };
    let mut out = Vec::new();
    for angle in f.angles.iter().filter(|a| desk.has_photo(a)) {
        let kinds: BTreeMap<String, String> = desk
            .store()
            .origins_of_photo(angle)?
            .into_iter()
            .map(|o| (o.climb_uuid, o.kind))
            .collect();
        let current: Vec<Line> = desk
            .sidecar(angle)
            .map_or_default(|s| s.lines.into_iter().filter(drawn).collect());
        let from_key = |c: &str| kinds.get(c).is_some_and(|k| FROM_KEY.contains(&k.as_str()));
        // A hand line on the angle stays, unless asked to give way to the key.
        let pinned =
            |c: &str| !replace_drawn && current.iter().any(|l| l.climb_uuid == c) && !from_key(c);
        let mut done = Recarried {
            photo: angle.clone(),
            ..Recarried::default()
        };
        let lines: Vec<&Line> = to_carry
            .iter()
            .copied()
            .filter(|l| {
                if pinned(&l.climb_uuid) {
                    done.pinned.push(l.climb_uuid.clone());
                    false
                } else {
                    true
                }
            })
            .collect();
        let carried: Vec<(String, Carried)> = match (&key_feat, lines.is_empty()) {
            (Some(kf), false) => {
                let Some((af, role)) = features(st, angle)? else {
                    continue;
                };
                if role != Role::Reference {
                    continue;
                }
                lines
                    .iter()
                    .map(|l| l.climb_uuid.clone())
                    .zip(carry(kf, &af, &lines, &st.params))
                    .collect()
            }
            _ => vec![],
        };
        let removable: HashSet<String> = gone
            .iter()
            .filter(|c| current.iter().any(|l| &l.climb_uuid == *c) && !pinned(c))
            .cloned()
            .collect();
        let saved = desk.update_lines(angle, |now| {
            let mut next: Vec<Line> = now.map_or_default(|s| s.lines.clone());
            next.retain(|l| !removable.contains(&l.climb_uuid));
            let mut changed = !removable.is_empty();
            for (c, x) in &carried {
                match x {
                    Carried::Redrawn(l) => {
                        let mut l = l.clone();
                        if let Some(old) = next.iter_mut().find(|o| &o.climb_uuid == c) {
                            // Keep what was noted on the line here.
                            l.note.clone_from(&old.note);
                            *old = l;
                        } else {
                            next.push(l);
                        }
                        changed = true;
                    }
                    Carried::Unplaced => {}
                }
            }
            changed.then_some(next)
        });
        match saved {
            Ok(None | Some(Ok(_))) => {}
            Ok(Some(Err(issues))) => {
                eprintln!("faces: {angle} refused: {issues:?}");
                continue;
            }
            Err(e) => {
                eprintln!("faces: {angle}: {e}");
                continue;
            }
        }
        let at = folder::now_rfc3339();
        let mut origins = Vec::new();
        for (c, x) in carried {
            match x {
                Carried::Redrawn(_) => {
                    origins.push(Origin {
                        photo_id: angle.clone(),
                        climb_uuid: c.clone(),
                        kind: "guess".into(),
                        from_photo: Some(key.clone()),
                        by: None,
                        approved_by: None,
                        at: at.clone(),
                        seq: 0,
                        method: Some("carried".into()),
                    });
                    done.carried.push(c);
                }
                Carried::Unplaced => done.unplaced.push(c),
            }
        }
        desk.record_origins(&origins);
        done.removed = removable.into_iter().collect();
        done.removed.sort();
        eprintln!(
            "faces: {face} key {key} -> {angle}: {} carried, {} unplaced, {} pinned, {} removed",
            done.carried.len(),
            done.unplaced.len(),
            done.pinned.len(),
            done.removed.len()
        );
        out.push(done);
    }
    Ok(out)
}

/// Photos that are angles of some face and the key of none: their lines come
/// from keys, so they never spread (a fix there stays there), and spreading
/// from other photos leaves them alone.
pub fn angle_only_photos(desk: &State) -> HashSet<String> {
    let faces = desk.store().faces().unwrap_or_default();
    let keys: HashSet<&str> = faces.iter().map(|f| f.key_photo.as_str()).collect();
    faces
        .iter()
        .flat_map(|f| f.angles.iter())
        .filter(|a| !keys.contains(a.as_str()))
        .cloned()
        .collect()
}

/// Every photo that is an angle of some face.
pub fn angle_photos(desk: &State) -> HashSet<String> {
    desk.store()
        .faces()
        .unwrap_or_default()
        .into_iter()
        .flat_map(|f| f.angles)
        .collect()
}

/// The faces whose key is photo `id`.
pub fn faces_keyed_by(desk: &State, id: &str) -> Vec<String> {
    desk.store()
        .faces()
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.key_photo == id)
        .map(|f| f.id)
        .collect()
}
