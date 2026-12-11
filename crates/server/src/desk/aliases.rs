//! Local climbs that appeared in `OpenBeta`.

use super::{Actor, ApiError, Scope, Shared, State, crags};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::StatusCode;
use climbid_engine_topo::folder::{self, PhotoEntry};
use climbid_engine_topo::pack::{Climb, Pack};
use climbid_engine_topo::store::Alias;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---- Local climbs that appeared in OpenBeta ----

/// The area an alias to `climb` reaches: the parent of the climb's own area
/// (its formation's crag), so a `local:` slug that happens to repeat on another
/// crag is left alone there.
fn alias_reach(pack: &Pack, climb: &Climb) -> String {
    pack.areas
        .get(&climb.area_uuid)
        .and_then(|a| a.parent_uuid.clone())
        .unwrap_or_else(|| climb.area_uuid.clone())
}

impl State {
    /// The `OpenBeta` climb a `local:` climb on photo `entry` now is, if an alias
    /// says so and the photo is on that climb's crag.
    fn alias_for(
        &self,
        aliases: &BTreeMap<String, Alias>,
        entry: &PhotoEntry,
        local: &str,
    ) -> Option<Climb> {
        let pack = self.pack()?;
        let climb = pack.climbs.get(&aliases.get(local)?.climb_uuid)?;
        let area = entry.area.as_ref()?;
        pack.area_within(&area.uuid, &alias_reach(&pack, climb))
            .then(|| climb.clone())
    }

    /// Renames lines for `local:` climbs that have an alias to their `OpenBeta`
    /// id and name. A line whose new id is already on the photo stays as it is.
    pub(super) fn resolve_aliases(
        &self,
        entry: &PhotoEntry,
        lines: &mut [climbid_engine_topo::format::Line],
    ) {
        if !lines.iter().any(|l| l.climb_uuid.starts_with("local:")) {
            return;
        }
        let Ok(aliases) = self.store.aliases() else {
            return;
        };
        for i in 0..lines.len() {
            let Some(climb) = self.alias_for(&aliases, entry, &lines[i].climb_uuid) else {
                continue;
            };
            if lines.iter().any(|l| l.climb_uuid == climb.uuid) {
                continue;
            }
            lines[i].climb_uuid.clone_from(&climb.uuid);
            lines[i].climb_name.clone_from(&climb.name);
        }
    }
}

/// A `local:` climb drawn on photos, and `OpenBeta` climbs it might now be.
#[derive(Serialize, Debug)]
struct LocalClimb {
    local_uuid: String,
    name: String,
    /// Photos in the editor's crags with a line for it.
    photos: usize,
    /// Pack climbs of the same name on the same crag.
    candidates: Vec<CandidateOut>,
}

#[derive(Serialize, Debug)]
struct CandidateOut {
    climb_uuid: String,
    name: String,
    area_name: Option<String>,
    grade: Option<String>,
}

#[derive(Serialize, Debug)]
pub(super) struct AliasesOut {
    aliases: Vec<Alias>,
    /// Local climbs still drawn on photos, with likely `OpenBeta` matches.
    local: Vec<LocalClimb>,
}

/// Letters and digits only, lower case: "Pedestal  Crack!" and "pedestal crack" match.
fn same_name(a: &str, b: &str) -> bool {
    let k = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    !k(a).is_empty() && k(a) == k(b)
}

pub(super) async fn list_aliases(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
) -> Result<Json<AliasesOut>, ApiError> {
    let crags = crags(scope);
    tokio::task::spawn_blocking(move || {
        let aliases = st.store.aliases().map_err(ApiError::internal)?;
        let mut local: BTreeMap<String, LocalClimb> = BTreeMap::new();
        let mut areas_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let photos: Vec<PhotoEntry> = st
            .folder()
            .photos
            .values()
            .filter(|e| st.check_area(e, &crags).is_ok())
            .cloned()
            .collect();
        for e in photos {
            let Some(sc) = st.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            for l in sc
                .lines
                .iter()
                .filter(|l| l.climb_uuid.starts_with("local:"))
            {
                let row = local
                    .entry(l.climb_uuid.clone())
                    .or_insert_with(|| LocalClimb {
                        local_uuid: l.climb_uuid.clone(),
                        name: l.climb_name.clone(),
                        photos: 0,
                        candidates: vec![],
                    });
                row.photos += 1;
                if let Some(a) = &e.area {
                    areas_of
                        .entry(l.climb_uuid.clone())
                        .or_default()
                        .push(a.uuid.clone());
                }
            }
        }
        if let Some(pack) = st.pack().as_deref() {
            for row in local.values_mut() {
                let areas = areas_of.get(&row.local_uuid).cloned().unwrap_or_default();
                let mut c: Vec<CandidateOut> = pack
                    .climbs
                    .values()
                    .filter(|c| same_name(&c.name, &row.name))
                    .filter(|c| {
                        let reach = alias_reach(pack, c);
                        areas.iter().any(|a| pack.area_within(a, &reach))
                    })
                    .filter(|c| crags.allows(Some(pack), Some(&c.area_uuid)))
                    .map(|c| CandidateOut {
                        climb_uuid: c.uuid.clone(),
                        name: c.name.clone(),
                        area_name: pack.areas.get(&c.area_uuid).map(|a| a.name.clone()),
                        grade: c.grade.clone(),
                    })
                    .collect();
                c.sort_by(|a, b| a.climb_uuid.cmp(&b.climb_uuid));
                row.candidates = c;
            }
        }
        // Only aliases this editor could have set: to climbs on their crags.
        let aliases = aliases
            .into_values()
            .filter(|a| {
                let pack = st.pack();
                pack.as_deref()
                    .and_then(|p| p.climbs.get(&a.climb_uuid))
                    .is_some_and(|c| crags.allows(pack.as_deref(), Some(&c.area_uuid)))
            })
            .collect();
        Ok(Json(AliasesOut {
            aliases,
            local: local.into_values().collect(),
        }))
    })
    .await
    .map_err(ApiError::internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasIn {
    /// The `OpenBeta` climb UUID the local climb turned out to be.
    climb_uuid: String,
}

#[derive(Serialize, Debug)]
pub(super) struct AliasSet {
    alias: Alias,
    /// Photos whose lines moved to the `OpenBeta` id.
    moved: Vec<String>,
    /// Photos that already had a line under the `OpenBeta` id, so kept the local one.
    both: Vec<String>,
}

/// Records that `local` is `OpenBeta`'s `climb_uuid` and moves its lines on that
/// climb's crag over to the new id (each a normal save, kept in history).
pub(super) async fn put_alias(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(local): UrlPath<String>,
    body: String,
) -> Result<Json<AliasSet>, ApiError> {
    let input: AliasIn =
        serde_json::from_str(&body).map_err(|e| ApiError::unprocessable(format!("body: {e}")))?;
    if !local.starts_with("local:") || local.len() <= "local:".len() || local.len() > 200 {
        return Err(ApiError::unprocessable(
            "only a local: climb can have an alias",
        ));
    }
    let pack = st.pack();
    let pack = pack
        .as_deref()
        .ok_or_else(|| ApiError::unprocessable("this desk has no pack to check climbs against"))?;
    let climb = pack.climbs.get(&input.climb_uuid).cloned().ok_or_else(|| {
        ApiError::unprocessable(format!("{} is not a climb in the pack", input.climb_uuid))
    })?;
    let crags = crags(scope);
    if !crags.allows(Some(pack), Some(&climb.area_uuid)) {
        return Err(ApiError::forbidden(format!(
            "{} isn't on one of your crags",
            climb.name
        )));
    }
    let alias = Alias {
        local_uuid: local,
        climb_uuid: climb.uuid.clone(),
        by: actor.map(|Extension(Actor(who))| who),
        at: folder::now_rfc3339(),
    };
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        st2.store.set_alias(&alias).map_err(ApiError::internal)?;
        let photos: Vec<PhotoEntry> = st2.folder().photos.values().cloned().collect();
        let (mut moved, mut both) = (vec![], vec![]);
        for e in photos {
            let Some(sc) = st2.read_sidecar(&e.id).ok().flatten() else {
                continue;
            };
            if !sc.lines.iter().any(|l| l.climb_uuid == alias.local_uuid) {
                continue;
            }
            let aliases = st2.store.aliases().map_err(ApiError::internal)?;
            if st2.alias_for(&aliases, &e, &alias.local_uuid).is_none() {
                continue; // another crag's climb of the same slug
            }
            if sc.lines.iter().any(|l| l.climb_uuid == alias.climb_uuid) {
                both.push(e.id.clone());
                continue;
            }
            // The save maps the local line to the new id (resolve_aliases).
            match st2.update_lines(&e.id, |cur| cur.map(|s| s.lines.clone())) {
                Ok(Some(Ok(_))) => {
                    st2.store
                        .move_climb_records(&e.id, &alias.local_uuid, &alias.climb_uuid)
                        .map_err(ApiError::internal)?;
                    moved.push(e.id.clone());
                }
                Ok(Some(Err(issues))) => {
                    eprintln!("alias {}: {} refused: {issues:?}", alias.local_uuid, e.id);
                }
                Ok(None) => {}
                Err(err) => eprintln!("alias {}: {}: {err}", alias.local_uuid, e.id),
            }
        }
        eprintln!(
            "alias {} -> {}: {} photo(s) moved, {} had both",
            alias.local_uuid,
            alias.climb_uuid,
            moved.len(),
            both.len()
        );
        Ok(Json(AliasSet { alias, moved, both }))
    })
    .await
    .map_err(ApiError::internal)?
}

/// Forgets an alias set by mistake. Lines already moved stay; draw or rename
/// them on the desk to undo.
pub(super) async fn delete_alias(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(local): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    let crags = crags(scope);
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let aliases = st2.store.aliases().map_err(ApiError::internal)?;
        let Some(a) = aliases.get(&local) else {
            return Ok(StatusCode::NOT_FOUND);
        };
        let theirs = st2
            .pack()
            .as_deref()
            .and_then(|p| p.climbs.get(&a.climb_uuid))
            .is_some_and(|c| crags.allows(st2.pack().as_deref(), Some(&c.area_uuid)));
        if !theirs {
            return Err(ApiError::forbidden(format!(
                "{local}'s climb isn't on one of your crags"
            )));
        }
        st2.store.remove_alias(&local).map_err(ApiError::internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(ApiError::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::app;
    use crate::desk::test_fixtures::{Crag, as_crag_admin, call, crag, draw, fixture_with, person};
    use climbid_engine_topo::pack::testing as pk;
    use std::sync::Arc;

    #[test]
    fn same_name_ignores_case_spaces_and_punctuation() {
        assert!(same_name("Pedestal Route", "pedestal  route"));
        assert!(same_name("Bill's Crack!", "bills crack"));
        assert!(!same_name("Pedestal Route", "Pedestal Route Direct"));
        assert!(!same_name("", ""));
        assert!(!same_name("!!", "??"));
    }

    const LOCAL: &str = "local:pedestal-route";

    fn line_ids(c: &Crag, id: &str) -> Vec<(String, String)> {
        c.st.read_sidecar(id)
            .unwrap()
            .unwrap()
            .lines
            .into_iter()
            .map(|l| (l.climb_uuid, l.climb_name))
            .collect()
    }

    #[tokio::test]
    async fn an_alias_moves_a_local_climbs_lines_on_its_crag_and_maps_later_saves() {
        let c = crag();
        // Drawn before OpenBeta listed it: on ped_1 alone, on flat_1 beside a
        // line already under the OpenBeta id, and a same-named local climb on
        // West Bluff, another crag.
        draw(&c, "ped_1", &[(LOCAL, "Pedestal Route")]).await;
        draw(
            &c,
            "flat_1",
            &[
                (LOCAL, "Pedestal Route"),
                (pk::PEDESTAL_CLIMB, "Pedestal Route"),
            ],
        )
        .await;
        draw(&c, "west_1", &[(LOCAL, "Pedestal Route")]).await;
        let today = &folder::now_rfc3339()[..10];
        let check_uri = format!("/api/photos/ped_1/checks/{LOCAL}");
        let everyone = app(c.st.clone()).layer(Extension(Actor(person(&c, "perry@x"))));
        let (s, _) = call(
            &everyone,
            "PUT",
            &check_uri,
            Some(format!(r#"{{"checked_on": "{today}"}}"#)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);

        // The list shows the local climb and the OpenBeta climb of the same name.
        let (s, list) = call(&everyone, "GET", "/api/aliases", None).await;
        assert_eq!(s, StatusCode::OK, "{list}");
        assert_eq!(list["aliases"], serde_json::json!([]));
        let local = &list["local"][0];
        assert_eq!(local["local_uuid"], LOCAL);
        assert_eq!(local["photos"], 3);
        assert_eq!(local["candidates"][0]["climb_uuid"], pk::PEDESTAL_CLIMB);
        assert_eq!(local["candidates"].as_array().unwrap().len(), 1);

        let east = as_crag_admin(&c, &[pk::PARK]).layer(Extension(Actor(person(&c, "crag@x"))));
        let uri = format!("/api/aliases/{LOCAL}");
        let (s, out) = call(
            &east,
            "PUT",
            &uri,
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(out["moved"], serde_json::json!(["ped_1"]));
        assert_eq!(out["both"], serde_json::json!(["flat_1"]));
        assert_eq!(out["alias"]["by"], "crag@x");
        // Moved, with the pack's name, the old version kept; its check and
        // origin moved too.
        assert_eq!(
            line_ids(&c, "ped_1"),
            [(pk::PEDESTAL_CLIMB.to_string(), "Pedestal Route".to_string())]
        );
        assert!(
            !crate::testing::db::history(&c.annotations, "ped_1").is_empty(),
            "ped_1 has no history"
        );
        let checks = c.st.store().checks_of_photo("ped_1").unwrap();
        assert!(checks.contains_key(pk::PEDESTAL_CLIMB) && !checks.contains_key(LOCAL));
        assert_eq!(
            c.st.store().origins_of_photo("ped_1").unwrap()[0].climb_uuid,
            pk::PEDESTAL_CLIMB
        );
        // A photo with both lines keeps both; the other crag's photo is untouched.
        assert_eq!(line_ids(&c, "flat_1").len(), 2);
        assert_eq!(line_ids(&c, "west_1")[0].0, LOCAL);

        // Later saves that still send the local id (an old draft, say) land
        // under the OpenBeta id on that crag, and stay local elsewhere.
        draw(&c, "flat_1", &[(LOCAL, "Pedestal Route")]).await;
        assert_eq!(line_ids(&c, "flat_1")[0].0, pk::PEDESTAL_CLIMB);
        draw(&c, "west_1", &[(LOCAL, "Pedestal Route")]).await;
        assert_eq!(line_ids(&c, "west_1")[0].0, LOCAL);

        // Listed for the crag admin; removing it keeps the moved lines.
        let (_, list) = call(&east, "GET", "/api/aliases", None).await;
        assert_eq!(list["aliases"][0]["climb_uuid"], pk::PEDESTAL_CLIMB);
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        let (s, _) = call(&east, "DELETE", &uri, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(line_ids(&c, "ped_1")[0].0, pk::PEDESTAL_CLIMB);
    }

    #[tokio::test]
    async fn an_alias_needs_a_local_climb_a_pack_climb_and_your_crag() {
        let c = crag();
        draw(&c, "west_1", &[("local:other-side", "Other Side")]).await;
        let east = as_crag_admin(&c, &[pk::PARK]);
        let put = |local: &str, body: &str| {
            let east = east.clone();
            let uri = format!("/api/aliases/{local}");
            let body = body.to_string();
            async move { call(&east, "PUT", &uri, Some(body)).await }
        };
        let ok_body = format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB);
        for (what, local, body, want) in [
            (
                "not local",
                pk::BIG_FLAT_IRON.to_string(),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "bare local:",
                "local:".to_string(),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "too long",
                format!("local:{}", "x".repeat(200)),
                ok_body.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "not json",
                LOCAL.to_string(),
                "x".to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "unknown field",
                LOCAL.to_string(),
                format!(r#"{{"climb_uuid": "{}", "x": 1}}"#, pk::PEDESTAL_CLIMB),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "not in the pack",
                LOCAL.to_string(),
                r#"{"climb_uuid": "nope"}"#.to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "to another local",
                LOCAL.to_string(),
                r#"{"climb_uuid": "local:x"}"#.to_string(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "another crag's climb",
                "local:other-side".to_string(),
                format!(r#"{{"climb_uuid": "{}"}}"#, pk::WEST_CLIMB),
                StatusCode::FORBIDDEN,
            ),
        ] {
            let (s, out) = put(&local, &body).await;
            assert_eq!(s, want, "{what}: {out}");
        }
        assert!(
            c.st.store().aliases().unwrap().is_empty(),
            "nothing recorded"
        );
        assert_eq!(line_ids(&c, "west_1")[0].0, "local:other-side");
        // A super admin sets the West Bluff one; the East Bluff admin can't
        // see or remove it.
        let everyone = app(c.st.clone());
        let (s, _) = call(
            &everyone,
            "PUT",
            "/api/aliases/local:other-side",
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::WEST_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(line_ids(&c, "west_1")[0].0, pk::WEST_CLIMB);
        let (_, list) = call(&east, "GET", "/api/aliases", None).await;
        assert_eq!(list["aliases"], serde_json::json!([]));
        assert_eq!(list["local"], serde_json::json!([]), "west_1 isn't theirs");
        let (s, _) = call(&east, "DELETE", "/api/aliases/local:other-side", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert_eq!(c.st.store().aliases().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn without_a_pack_no_alias_can_be_set() {
        let f = fixture_with(|s| s);
        let no_pack = State::load(
            &f.state.folder().root.clone(),
            &f.annotations.with_file_name("other.db"),
            None,
        )
        .unwrap();
        let app = app(Arc::new(no_pack));
        let (s, out) = call(
            &app,
            "PUT",
            "/api/aliases/local:x",
            Some(format!(r#"{{"climb_uuid": "{}"}}"#, pk::PEDESTAL_CLIMB)),
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    }
}
