//! Reading and saving a photo's lines: versions, stale saves and line methods.

use super::origins::GUESSES;
use super::{Actor, ApiError, Scope, Shared, State, crags, infer_area};
use anyhow::Result;
use axum::Extension;
use axum::Json;
use axum::extract::{Path as UrlPath, State as AxState};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use climbid_engine_topo::folder;
use climbid_engine_topo::format::Sidecar;
use climbid_engine_topo::photo::PhotoFacts;
use climbid_engine_topo::store::{CLIENT_LINE_METHODS, Origin};
use climbid_engine_topo::validate::{self, Issue, Level};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize)]
struct AnnotationOut {
    sidecar: Sidecar,
    /// False when no sidecar exists yet and this is a fresh template.
    saved: bool,
    issues: Vec<Issue>,
    /// The saved version this is (None: nothing saved yet). The page sends it
    /// back with its save, so a save over someone else's newer one is refused.
    version: Option<String>,
}

/// A saved sidecar's version: a short hash of its stored text. Every save stamps
/// a new time, so two saves never share one.
pub fn version_of(json: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(json.as_bytes());
    climbid_engine_topo::photo::hex(&hash[..8])
}

/// The version a save was made from, from its headers: `If-Match: "<version>"`,
/// or `If-None-Match: *` for a photo that had no lines saved. No header (an older
/// page, a script): saved whatever is there, as before.
#[derive(Debug, PartialEq)]
enum Base {
    Any,
    Nothing,
    Version(String),
}

impl Base {
    fn from_headers(h: &HeaderMap) -> Self {
        let text = |name| {
            h.get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .map(str::trim)
        };
        if let Some(v) = text(header::IF_MATCH) {
            let v = v.strip_prefix("W/").unwrap_or(v).trim_matches('"');
            if v != "*" {
                return Base::Version(v.to_string());
            }
        }
        if text(header::IF_NONE_MATCH) == Some("*") {
            return Base::Nothing;
        }
        Base::Any
    }

    pub(super) fn allows(&self, current: Option<&str>) -> bool {
        match self {
            Base::Any => true,
            Base::Nothing => current.is_none(),
            Base::Version(v) => current.is_some_and(|c| version_of(c) == *v),
        }
    }
}

fn etag(version: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{version}\"")).expect("hex is a valid header")
}

pub(super) async fn get_annotation(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Response, ApiError> {
    let entry = &st.entry_in(&id, &crags(scope))?;
    let facts = st.facts(entry)?;
    let text = st
        .store
        .sidecar_json(&id)
        .map_err(|e| ApiError::internal(format!("{e:#}")))?;
    let Some(text) = text else {
        return Ok(Json(AnnotationOut {
            sidecar: folder::template(entry, &facts),
            saved: false,
            issues: vec![],
            version: None,
        })
        .into_response());
    };
    let sidecar = Sidecar::from_json(&text).map_err(|e| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("existing sidecar can't be read: {e}"),
        )
    })?;
    let pack = st.pack();
    let ctx = validate::Context {
        file_stem: Some(&id),
        photo: Some(&facts),
        pack: pack.as_deref(),
    };
    let issues = validate::validate(&sidecar, &ctx);
    let version = version_of(&text);
    let mut r = Json(AnnotationOut {
        sidecar,
        saved: true,
        issues,
        version: Some(version.clone()),
    })
    .into_response();
    r.headers_mut().insert(header::ETAG, etag(&version));
    Ok(r)
}

#[derive(Serialize)]
pub(super) struct SaveOut {
    saved: bool,
    issues: Vec<Issue>,
    sidecar: Option<Sidecar>,
    /// The new version, when saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// True when refused because someone saved this photo after the page read it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stale: bool,
}

/// What [`State::save_sidecar`] gives: the saved sidecar and its warnings, or
/// the issues that refused it.
type Checked = Result<Result<(Sidecar, Vec<Issue>), Vec<Issue>>, ApiError>;

/// What a desk save found under the edit lock.
enum Saving {
    /// Someone else saved since the page read it; nothing written.
    Stale,
    Done(Box<Done>),
}

struct Done {
    before: Option<Sidecar>,
    saved: Checked,
    version: Option<String>,
}

pub(super) async fn put_annotation(
    AxState(st): Shared,
    scope: Option<Extension<Scope>>,
    actor: Option<Extension<Actor>>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: String,
) -> Result<(StatusCode, Json<SaveOut>), ApiError> {
    st.entry_in(&id, &crags(scope))?;
    let base = Base::from_headers(&headers);
    let methods = match headers.get(LINE_METHODS_HEADER) {
        None => BTreeMap::new(),
        Some(v) => v
            .to_str()
            .map_err(|_| "not text".to_string())
            .and_then(line_methods)
            .map_err(|e| ApiError::bad_request(format!("{LINE_METHODS_HEADER}: {e}")))?,
    };
    let sidecar = match Sidecar::from_json(&body) {
        Ok(s) => s,
        Err(e) => {
            let issue = Issue {
                level: Level::Error,
                at: "(body)".into(),
                message: e.to_string(),
            };
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(SaveOut {
                    saved: false,
                    issues: vec![issue],
                    sidecar: None,
                    version: None,
                    stale: false,
                }),
            ));
        }
    };
    // Off the request thread: the save reads and writes SQLite, may hash the
    // photo, and may wait for another sidecar change to finish.
    let (st2, id2) = (st.clone(), id.clone());
    let saving = tokio::task::spawn_blocking(move || {
        // Held from reading `before` until saved, so a redraw can't slip in between.
        let _edit = st2.lock_edits();
        let text = st2.store.sidecar_json(&id2).ok().flatten();
        if !base.allows(text.as_deref()) {
            return Saving::Stale;
        }
        let before = text.and_then(|t| Sidecar::from_json(&t).ok());
        let saved = st2.save_sidecar(&id2, sidecar);
        let version = match &saved {
            Ok(Ok(_)) => st2
                .store
                .sidecar_json(&id2)
                .ok()
                .flatten()
                .map(|t| version_of(&t)),
            _ => None,
        };
        Saving::Done(Box::new(Done {
            before,
            saved,
            version,
        }))
    })
    .await
    .map_err(ApiError::internal)?;
    let (before, saved, version) = match saving {
        Saving::Stale => {
            return Ok((
                StatusCode::CONFLICT,
                Json(SaveOut {
                    saved: false,
                    issues: vec![Issue {
                        level: Level::Error,
                        at: "(save)".into(),
                        message: "Someone else saved this photo after you opened it. \
                                  Reload it to see their lines; your changes were not saved."
                            .into(),
                    }],
                    sidecar: None,
                    version: None,
                    stale: true,
                }),
            ));
        }
        Saving::Done(done) => {
            let Done {
                before,
                saved,
                version,
            } = *done;
            (before, saved, version)
        }
    };
    match saved {
        Ok(Ok((sidecar, issues))) => {
            let changed = changed_climbs(before.as_ref(), &sidecar);
            let by = actor.map(|Extension(Actor(who))| who);
            st.record_origins(
                &changed
                    .iter()
                    .map(|c| Origin {
                        photo_id: id.clone(),
                        climb_uuid: c.clone(),
                        kind: "drawn".into(),
                        from_photo: None,
                        by: by.clone(),
                        approved_by: None,
                        at: folder::now_rfc3339(),
                        seq: 0,
                        method: Some(method_of(&methods, c)),
                    })
                    .collect::<Vec<_>>(),
            );
            let hook = st
                .on_edit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook
                && !changed.is_empty()
            {
                hook(id.clone(), changed);
            }
            // Climbs taken off a face's key come off its angles too.
            let removed: Vec<String> = before
                .iter()
                .flat_map(|b| b.lines.iter())
                .filter(|l| l.is_drawn())
                .filter(|l| {
                    !sidecar
                        .lines
                        .iter()
                        .any(|n| n.climb_uuid == l.climb_uuid && n.is_drawn())
                })
                .map(|l| l.climb_uuid.clone())
                .collect();
            if !removed.is_empty() {
                for face in crate::faces::faces_keyed_by(&st, &id) {
                    st.face_changed(&face, Some(removed.clone()), false);
                }
            }
            Ok((
                StatusCode::OK,
                Json(SaveOut {
                    saved: true,
                    issues,
                    sidecar: Some(sidecar),
                    version,
                    stale: false,
                }),
            ))
        }
        Ok(Err(issues)) => Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(SaveOut {
                saved: false,
                issues,
                sidecar: None,
                version: None,
                stale: false,
            }),
        )),
        Err(e) => Err(e),
    }
}

/// The request header in which the desk says how it made each line it sends:
/// a JSON object from climb uuid to one of [`CLIENT_LINE_METHODS`].
pub const LINE_METHODS_HEADER: &str = "x-line-methods";
/// Most climbs one save can name a method for.
const MAX_LINE_METHODS: usize = 200;

/// Reads a page's claims of how it made each line: `{"<climb uuid>": "snapped"}`.
/// Only the methods a person's own drawing can have; `carried` and `guess` are
/// the server's to set.
pub fn line_methods(text: &str) -> Result<BTreeMap<String, String>, String> {
    if text.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let map: BTreeMap<String, String> =
        serde_json::from_str(text).map_err(|e| format!("not a JSON object of strings: {e}"))?;
    if map.len() > MAX_LINE_METHODS {
        return Err(format!("at most {MAX_LINE_METHODS} climbs"));
    }
    for (climb, m) in &map {
        if climb.is_empty() || climb.len() > 200 {
            return Err("each climb uuid is 1 to 200 characters".into());
        }
        if !CLIENT_LINE_METHODS.contains(&m.as_str()) {
            return Err(format!("{m:?} is not one of {CLIENT_LINE_METHODS:?}"));
        }
    }
    Ok(map)
}

/// How the line for `climb` was made, by the page's word; `hand` when it didn't say.
pub fn method_of(methods: &BTreeMap<String, String>, climb: &str) -> String {
    methods.get(climb).cloned().unwrap_or_else(|| "hand".into())
}

/// Climbs drawn (two points or more) in `after` whose line is new or moved since
/// `before`. A name, note or start/end change alone doesn't count.
fn changed_climbs(before: Option<&Sidecar>, after: &Sidecar) -> Vec<String> {
    after
        .lines
        .iter()
        .filter(|l| l.is_drawn())
        .filter(|l| {
            !before.is_some_and(|b| {
                b.lines.iter().any(|o| {
                    o.climb_uuid == l.climb_uuid && o.points == l.points && o.hidden == l.hidden
                })
            })
        })
        .map(|l| l.climb_uuid.clone())
        .collect()
}

impl State {
    /// Checks and saves `sidecar` for photo `id`, as a desk save does: stamps the
    /// photo's hash and the time, keeps the previous version, and tells the live
    /// index. `Ok(Err(issues))`: refused, nothing written.
    #[allow(clippy::type_complexity)]
    pub(super) fn save_sidecar(
        &self,
        id: &str,
        mut sidecar: Sidecar,
    ) -> Result<Result<(Sidecar, Vec<Issue>), Vec<Issue>>, ApiError> {
        let entry = &self.entry(id)?;
        let facts = self.facts(entry)?;
        sidecar.photo.sha256 = Some(facts.sha256.clone());
        sidecar.updated_at = folder::now_rfc3339();
        // The desk's area for the photo is the one its sidecar carries.
        if let Some(a) = &entry.area {
            sidecar.photo.area_uuid = Some(a.uuid.clone());
        }
        // A local climb OpenBeta has since listed is saved under its new id.
        self.resolve_aliases(entry, &mut sidecar.lines);
        let pack = self.pack();
        let ctx = validate::Context {
            file_stem: Some(id),
            photo: Some(&facts),
            pack: pack.as_deref(),
        };
        let issues = validate::validate(&sidecar, &ctx);
        if validate::has_errors(&issues) {
            return Ok(Err(issues));
        }
        let _w = self.lock_writes();
        // Deleted while this save was being checked: don't bring its sidecar back.
        self.entry(id)?;
        // A photo with no area may get one from the climbs just drawn on it.
        let inferred = match (&entry.area, self.pack().as_deref()) {
            (None, Some(pack)) => infer_area(pack, entry, Some(&sidecar)),
            _ => None,
        };
        if let Some((tag, _)) = &inferred {
            sidecar.photo.area_uuid = Some(tag.uuid.clone());
        }
        // A photo of a boulder is matched before any problem on it is marked.
        // Without a pack, what the photo was last saved as stands.
        if let Some(pack) = pack.as_deref() {
            sidecar.photo.boulder = sidecar
                .photo
                .area_uuid
                .as_deref()
                .is_some_and(|a| pack.is_boulder_area(a));
        }
        self.store
            .put_sidecar(id, &sidecar.to_json_pretty(), self.keep_history)
            .map_err(ApiError::internal)?;
        self.forget_status(id);
        if let Some((tag, from)) = inferred {
            self.areas_mut()
                .found
                .insert(id.to_string(), (tag.clone(), from));
            if let Some(e) = self
                .folder
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .photos
                .get_mut(id)
            {
                e.area = Some(tag);
            }
        }
        if let Some(hook) = &self.on_save {
            hook(id.to_string(), entry.path.clone(), sidecar.clone());
        }
        Ok(Ok((sidecar, issues)))
    }

    /// Saves lines for a photo from outside the desk (an approved or admin
    /// suggestion): the photo's own template with these `lines`. `Ok(Err(issues))`
    /// when they don't pass the checks; nothing is written then.
    pub fn save_lines(
        &self,
        id: &str,
        lines: Vec<climbid_engine_topo::format::Line>,
    ) -> Result<Result<Vec<Issue>, Vec<Issue>>, String> {
        self.update_lines(id, |_| Some(lines))
            .map(|saved| saved.expect("always saves"))
    }

    /// Reads photo `id`'s saved sidecar (`None`: it has none yet), lets `change`
    /// decide its new lines, and saves them, with no other sidecar change in
    /// between. `change` returning `None` saves nothing and gives `Ok(None)`.
    /// The new lines go on the saved sidecar, or on the photo's template.
    #[allow(clippy::type_complexity)]
    pub fn update_lines(
        &self,
        id: &str,
        change: impl FnOnce(Option<&Sidecar>) -> Option<Vec<climbid_engine_topo::format::Line>>,
    ) -> Result<Option<Result<Vec<Issue>, Vec<Issue>>>, String> {
        let _edit = self.lock_edits();
        let current = self.read_sidecar(id).ok().flatten();
        let Some(lines) = change(current.as_ref()) else {
            return Ok(None);
        };
        let mut sidecar = if let Some(s) = current {
            s
        } else {
            let entry = self.entry(id).map_err(|e| e.1)?;
            let facts = self.facts(&entry).map_err(|e| e.1)?;
            folder::template(&entry, &facts)
        };
        sidecar.lines = lines;
        match self.save_sidecar(id, sidecar) {
            Ok(Ok((_, issues))) => Ok(Some(Ok(issues))),
            Ok(Err(issues)) => Ok(Some(Err(issues))),
            Err(e) => Err(e.1),
        }
    }

    /// The saved sidecar of photo `id`, if it has a readable one.
    pub fn sidecar(&self, id: &str) -> Option<Sidecar> {
        self.read_sidecar(id).ok().flatten()
    }

    /// The file of photo `id`, while it's on the desk.
    pub fn photo_path(&self, id: &str) -> Option<PathBuf> {
        self.folder().photos.get(id).map(|e| e.path.clone())
    }

    /// Photo `id`'s hash and its details as the desk has them (the saved
    /// sidecar's, else its template's: where it was taken, its role), while
    /// it's on the desk.
    pub fn photo_hash_and_details(
        &self,
        id: &str,
    ) -> Option<(String, climbid_engine_topo::format::Photo)> {
        let entry = self.entry(id).ok()?;
        let facts = self.facts(&entry).ok()?;
        let photo = match self.read_sidecar(id).ok().flatten() {
            Some(s) => s.photo,
            None => folder::template(&entry, &facts).photo,
        };
        Some((facts.sha256, photo))
    }

    /// The climbs whose line on photo `id` is still an unchecked guess: carried
    /// from another photo when it was added, or left as Identify drew it.
    pub fn guessed_climbs(&self, id: &str) -> std::collections::HashSet<String> {
        self.store
            .origins_of_photo(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|o| GUESSES.contains(&o.kind.as_str()))
            .map(|o| o.climb_uuid)
            .collect()
    }

    /// Checks `lines` as a sidecar for a photo that isn't on the desk yet.
    pub fn check_lines(
        &self,
        photo: climbid_engine_topo::format::Photo,
        facts: &PhotoFacts,
        lines: Vec<climbid_engine_topo::format::Line>,
    ) -> Vec<Issue> {
        let id = photo.id.clone();
        let mut s = Sidecar::new(photo, folder::now_rfc3339());
        s.lines = lines;
        let pack = self.pack();
        let ctx = validate::Context {
            file_stem: Some(&id),
            photo: Some(facts),
            pack: pack.as_deref(),
        };
        validate::validate(&s, &ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desk::test_fixtures::{
        Fixture, fixture, fixture_with, history, line, save_one_line,
    };
    use axum::body::Body;
    use axum::http::Request;
    use climbid_engine_topo::pack::testing as pk;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_line_update_that_changes_nothing_writes_nothing() {
        let f = fixture_with(State::with_history);
        save_one_line(&f, "Big Flat Iron").await;
        let before = crate::testing::db::text(&f.annotations, "flat_1");
        let mut seen = None;
        let out = f.state.update_lines("flat_1", |current| {
            seen = current.map(|s| s.lines.len());
            None
        });
        assert_eq!(out, Ok(None));
        assert_eq!(seen, Some(1), "it was shown the saved lines");
        assert_eq!(crate::testing::db::text(&f.annotations, "flat_1"), before);
        let left = history(&f);
        assert!(left.is_empty(), "{left:?}");
    }

    #[tokio::test]
    async fn without_a_sidecar_a_line_update_starts_from_the_photos_template() {
        let f = fixture();
        let out = f.state.update_lines("flat_1", |current| {
            assert!(current.is_none());
            Some(vec![line(pk::BIG_FLAT_IRON, "Big Flat Iron", 0.4)])
        });
        assert!(matches!(out, Ok(Some(Ok(_)))), "{out:?}");
        let s = f.state.sidecar("flat_1").unwrap();
        assert_eq!(s.lines.len(), 1);
        assert_eq!(s.photo.area_uuid.as_deref(), Some(pk::FLATIRON));
        // An unknown photo gets nothing written.
        assert!(f.state.update_lines("nope", |_| Some(vec![])).is_err());
        assert!(!crate::testing::db::has(&f.annotations, "nope"));
    }

    #[tokio::test]
    async fn without_history_nothing_extra_is_written() {
        let f = fixture();
        save_one_line(&f, "Big Flat Iron").await;
        save_one_line(&f, "Big Flat Iron").await;
        let left = history(&f);
        assert!(left.is_empty(), "{left:?}");
    }

    /// A save with these precondition headers; the status, the body and the
    /// response's `ETag`.
    async fn put_with(
        f: &Fixture,
        sidecar: &serde_json::Value,
        headers: &[(&str, &str)],
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder()
            .method("PUT")
            .uri("/api/photos/flat_1/annotation");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Body::from(sidecar.to_string())).unwrap();
        let res = f.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The method recorded for photo `flat_1`'s line for `climb`.
    fn method_on_flat(f: &Fixture, climb: &str) -> Option<String> {
        f.state
            .store
            .origins_of_photo("flat_1")
            .unwrap()
            .into_iter()
            .find(|o| o.climb_uuid == climb)
            .and_then(|o| o.method)
    }

    #[tokio::test]
    async fn a_desk_save_with_a_bad_line_methods_header_is_refused_and_saves_nothing() {
        let f = fixture();
        let (a, _) = get_annotation_with_etag(&f).await;
        let sc = with_line(&a["sidecar"], "Big Flat Iron", 0.1);
        let many: serde_json::Map<String, serde_json::Value> = (0..=MAX_LINE_METHODS)
            .map(|i| (format!("local:c{i}"), serde_json::json!("hand")))
            .collect();
        let many = serde_json::Value::Object(many).to_string();
        let cases = [
            ("not json", "snapped".to_string()),
            ("a list", r#"["snapped"]"#.to_string()),
            ("not a string", format!(r#"{{"{}": 3}}"#, pk::BIG_FLAT_IRON)),
            (
                "unknown",
                format!(r#"{{"{}": "magic"}}"#, pk::BIG_FLAT_IRON),
            ),
            (
                "carried is the server's",
                format!(r#"{{"{}": "carried"}}"#, pk::BIG_FLAT_IRON),
            ),
            (
                "guess is the server's",
                format!(r#"{{"{}": "guess"}}"#, pk::BIG_FLAT_IRON),
            ),
            ("empty climb", r#"{"": "hand"}"#.to_string()),
            ("too many", many),
        ];
        for (what, header) in cases {
            let (s, out) = put_with(&f, &sc, &[(LINE_METHODS_HEADER, &header)]).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{what}: {out}");
            assert!(
                out["error"].as_str().unwrap().contains(LINE_METHODS_HEADER),
                "{what}: {out}"
            );
            assert!(!crate::testing::db::has(&f.annotations, "flat_1"), "{what}");
            let left = f.state.store.origins_of_photo("flat_1").unwrap();
            assert!(left.is_empty(), "{left:?}");
        }
        // An empty header is the same as none.
        let (s, out) = put_with(&f, &sc, &[(LINE_METHODS_HEADER, " ")]).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(
            method_on_flat(&f, pk::BIG_FLAT_IRON).as_deref(),
            Some("hand")
        );
    }

    #[test]
    fn line_methods_reads_only_what_a_person_can_claim() {
        let m = line_methods(
            r#"{"a": "hand", "b": "snapped", "c": "named_by_order", "d": "manual_aligned", "e": "traced"}"#,
        )
        .unwrap();
        assert_eq!(m.len(), 5);
        assert_eq!(method_of(&m, "e"), "traced");
        assert_eq!(method_of(&m, "b"), "snapped");
        assert_eq!(method_of(&m, "zzz"), "hand");
        assert!(line_methods("").unwrap().is_empty());
        assert!(line_methods("{}").unwrap().is_empty());
        for bad in [
            "[]",
            "null",
            r#"{"a": "carried"}"#,
            r#"{"a": "guess"}"#,
            r#"{"a": "HAND"}"#,
            r#"{"a": null}"#,
        ] {
            assert!(line_methods(bad).is_err(), "{bad}");
        }
        let long = format!(r#"{{"{}": "hand"}}"#, "x".repeat(201));
        assert!(line_methods(&long).is_err());
    }

    fn with_line(sidecar: &serde_json::Value, name: &str, x: f64) -> serde_json::Value {
        let mut s = sidecar.clone();
        s["lines"] = serde_json::json!([{
            "climb_uuid": pk::BIG_FLAT_IRON, "climb_name": name,
            "points": [[x, 0.9], [x + 0.05, 0.3]]
        }]);
        s
    }

    async fn get_annotation_with_etag(f: &Fixture) -> (serde_json::Value, Option<String>) {
        let res = f
            .app
            .clone()
            .oneshot(
                Request::get("/api/photos/flat_1/annotation")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let etag = res
            .headers()
            .get(header::ETAG)
            .map(|v| v.to_str().unwrap().to_string());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (serde_json::from_slice(&bytes).unwrap(), etag)
    }

    #[tokio::test]
    async fn a_save_from_an_old_copy_of_the_lines_is_refused_and_writes_nothing() {
        let f = fixture_with(State::with_history);
        // Nothing saved yet: no version, no ETag.
        let (a, etag) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], serde_json::Value::Null);
        assert_eq!(etag, None);
        let template = a["sidecar"].clone();

        // Two people open the unsaved photo. The first save wins...
        let (s, one) = put_with(
            &f,
            &with_line(&template, "Ann's", 0.3),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{one}");
        let v1 = one["version"].as_str().unwrap().to_string();
        assert_eq!(v1.len(), 16);
        // ...the second, also made from nothing, is refused.
        let (s, two) = put_with(
            &f,
            &with_line(&template, "Bo's", 0.6),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{two}");
        assert_eq!(two["saved"], false);
        assert_eq!(two["stale"], true);
        assert!(
            two["issues"][0]["message"]
                .as_str()
                .unwrap()
                .contains("Reload")
        );
        assert!(crate::testing::db::text(&f.annotations, "flat_1").contains("Ann's"));

        // Reading again gives the version just saved, in the body and as an ETag.
        let (a, etag) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], v1.as_str());
        assert_eq!(etag.as_deref(), Some(format!("\"{v1}\"").as_str()));

        // Bo reloads and saves from v1: fine, and the version moves on.
        let quoted = format!("\"{v1}\"");
        let (s, three) = put_with(
            &f,
            &with_line(&a["sidecar"], "Bo's", 0.6),
            &[("if-match", &quoted)],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{three}");
        let v2 = three["version"].as_str().unwrap().to_string();
        assert_ne!(v2, v1);
        // Ann, still on v1, is refused now, quoted or bare, weak or strong.
        for tag in [quoted.clone(), v1.clone(), format!("W/\"{v1}\"")] {
            let (s, body) = put_with(
                &f,
                &with_line(&a["sidecar"], "Ann again", 0.2),
                &[("if-match", &tag)],
            )
            .await;
            assert_eq!(s, StatusCode::CONFLICT, "{tag}: {body}");
        }
        // So is a save claiming there was nothing there.
        let (s, _) = put_with(
            &f,
            &with_line(&a["sidecar"], "Ann again", 0.2),
            &[("if-none-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        // Nothing refused was written or kept as history.
        let now = crate::testing::db::text(&f.annotations, "flat_1");
        assert!(now.contains("Bo's") && !now.contains("Ann again"));
        assert_eq!(history(&f).len(), 1);
        let (a, _) = get_annotation_with_etag(&f).await;
        assert_eq!(a["version"], v2.as_str());
    }

    #[tokio::test]
    async fn a_save_without_a_version_still_saves_as_before() {
        let f = fixture();
        // An older page, a script, or `If-Match: *`: last writer wins, as before.
        let (s, body) = save_one_line(&f, "Old Page").await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (a, _) = get_annotation_with_etag(&f).await;
        let (s, body) = put_with(
            &f,
            &with_line(&a["sidecar"], "Star", 0.5),
            &[("if-match", "*")],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (s, _) = save_one_line(&f, "Old Page Again").await;
        assert_eq!(s, StatusCode::OK);
        assert!(crate::testing::db::text(&f.annotations, "flat_1").contains("Old Page Again"));
    }

    #[tokio::test]
    async fn a_stale_save_that_is_also_invalid_is_refused_as_stale() {
        let f = fixture();
        let (a, _) = get_annotation_with_etag(&f).await;
        let (s, _) = save_one_line(&f, "First").await;
        assert_eq!(s, StatusCode::OK);
        let mut bad = with_line(&a["sidecar"], "Off the photo", 0.3);
        bad["lines"][0]["points"][0][0] = serde_json::json!(1.7);
        let (s, body) = put_with(&f, &bad, &[("if-none-match", "*")]).await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        // A current but invalid one gets the checks' answer.
        let (a, _) = get_annotation_with_etag(&f).await;
        let v = format!("\"{}\"", a["version"].as_str().unwrap());
        let mut bad = with_line(&a["sidecar"], "Off the photo", 0.3);
        bad["lines"][0]["points"][0][0] = serde_json::json!(1.7);
        let (s, body) = put_with(&f, &bad, &[("if-match", &v)]).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body.get("stale"), None);
    }

    #[tokio::test]
    async fn a_redraw_between_opening_and_saving_makes_the_desk_save_stale() {
        let f = fixture_with(State::with_history);
        let (s, _) = save_one_line(&f, "Drawn").await;
        assert_eq!(s, StatusCode::OK);
        let (a, _) = get_annotation_with_etag(&f).await;
        let v = format!("\"{}\"", a["version"].as_str().unwrap());
        // Canonical lines redraw it from another photo meanwhile.
        f.state
            .update_lines("flat_1", |_| {
                Some(vec![line(pk::BIG_FLAT_IRON, "Redrawn", 0.7)])
            })
            .unwrap()
            .unwrap()
            .unwrap();
        let (s, _) = put_with(
            &f,
            &with_line(&a["sidecar"], "Desk", 0.2),
            &[("if-match", &v)],
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert!(crate::testing::db::text(&f.annotations, "flat_1").contains("Redrawn"));
    }

    #[test]
    fn versions_are_short_stable_hashes_of_the_stored_text() {
        assert_eq!(version_of("abc"), version_of("abc"));
        assert_ne!(version_of("abc"), version_of("abd"));
        assert_eq!(version_of("abc").len(), 16);
        assert!(version_of("x").chars().all(|c| c.is_ascii_hexdigit()));
        let h = |pairs: &[(&str, &str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    HeaderValue::from_str(v).unwrap(),
                );
            }
            Base::from_headers(&m)
        };
        assert_eq!(h(&[]), Base::Any);
        assert_eq!(h(&[("if-match", "*")]), Base::Any);
        assert_eq!(h(&[("if-none-match", "*")]), Base::Nothing);
        assert_eq!(h(&[("if-none-match", "\"abc\"")]), Base::Any);
        assert_eq!(h(&[("if-match", "\"ab12\"")]), Base::Version("ab12".into()));
        assert_eq!(
            h(&[("if-match", "W/\"ab12\"")]),
            Base::Version("ab12".into())
        );
        assert_eq!(
            h(&[("if-match", "\"ab12\""), ("if-none-match", "*")]),
            Base::Version("ab12".into()),
            "If-Match wins"
        );
        assert!(Base::Any.allows(None) && Base::Any.allows(Some("x")));
        assert!(Base::Nothing.allows(None) && !Base::Nothing.allows(Some("x")));
        let v = Base::Version(version_of("x"));
        assert!(v.allows(Some("x")) && !v.allows(Some("y")) && !v.allows(None));
    }
}
